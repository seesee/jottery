/**
 * Moving an account to a new sealed copy (docs/sync-protocol.md, "Moving an account"): one from
 * before sealed sync, or a sealed one that gets another key. This device reads the whole account
 * from the server, sends it sealed under a new key beside the copy in use, and then has the server
 * switch. What is deleted after that is gone for good, so the order of the steps is the protocol's:
 * nothing is forgotten before the server has the new one, and nothing is left behind unasked.
 *
 * It has the turn of a sync from its start to its end, so this device's own syncs don't change what
 * it reads. Writing goes on meanwhile, and goes up once the device has joined. Until the commit
 * nothing of the vault is changed, but for the copies of notes that the person asks for.
 *
 * It can be stopped anywhere, and called again: what is stored says where it was.
 *
 * Only for accounts on a server that is run with `SEALED_SYNC`.
 */

import type { IDBPTransaction } from 'idb';
import { CryptoError } from '../errors';
import type { MoveItem, MoveRecord, MoveTrouble, Note, NoteVersion, SealedItem, SealedKind } from '../types';
import { asTimestampString } from '../utils/timestamps';
import { AuthApiError } from './authService';
import { applyContentHash, cryptoService } from './crypto';
import { getDB, STORES, writeTogether, type JotteryDB } from './db';
import { finishPasswordChange, serverWrappingIterations, unwrapServerBlob } from './initService';
import { keyManager, requireMasterKey } from './keyManager';
import { isSameSave } from './noteRepository';
import type { NoteBody, VersionBody } from './sealedBody';
import {
  commitMove, countedSize, endMove, getOldWrappedKey, listMove, putMoveBlob, putMoveItems, SealedSyncError, startMove,
  type HeldName, type MoveCommit, type OldWrappedKey, type RefusedItem, type SealedServer, type StartedMove, type Vault,
} from './sealedClient';
import { deriveSyncKeys, generateSyncKey, type SyncKeys } from './sealedFormat';
import { bodyOfNote, bodyOfSearch, bodyOfVersion, noteFrom, sealBody, sealFile, versionFrom } from './sealedItems';
import { inThisTurn, join, joinWith, joinWithOwnKey, type JoinResult, type JoinStop } from './sealedJoin';
import {
  leadingOn, legacySource, opensAnything, pagesAfter, readySource, UnknownKind, UnmovableFile,
  type MoveSource, type Patiently, type SourceFile, type SourceItem, type Trouble,
} from './sealedMoveSource';
import {
  aboutRow, discardMove, nameRows, openAbout, partsOf, putRow, readAllRows, readRows, rowName, settleRows, storeRows, type RowName,
} from './sealedMoveRecord';
import { itemsAtMost } from './sealedPull';
import { stopFor, SyncStopped, type StopReason } from './sealedRun';
import {
  hashOf, isOwnText, keepCommitText, requireSyncOn, opensWith, ownConnection, readSituation, sendOwedKey, settleOwnKey, STOPS, storeFor, wrapOnce,
  type AccountSituation, type Asker, type CommitText, type WrappedOnce,
} from './sealedVault';
import { alone, whileMoving } from './syncLock';
import { moveItemKey, putMoveIn, startMoveIn, storedKeyOf, syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { shownName } from './syncTexts';
import { envelopeOpenedBy, type Envelope } from './vaultPassword';

// ---------------------------------------------------------------- What is asked, and what comes of it

export type MovePurpose = 'upgrade' | 'replaceKey';

export interface MoveProgress {
  /** Of what the server counts: items, or only the notes of an account from before sealed sync */
  read: number;
  /** Absent where the server doesn't say */
  of?: number;
  /** Items and files that the new copy has taken in this call */
  sent: number;
  files: number;
}

export interface MoveOptions {
  purpose: MovePurpose;
  /** The notes password that the account has now */
  password: string;
  /** For `replaceKey`: the one that the new key is for. Without it, the same */
  newPassword?: string;
  /** End another device's move, if nothing has been heard of it for a quarter of an hour */
  takeOver?: boolean;
  /** What the person was shown and agreed to leave behind, as `needsAgreement` gave it. What has changed since is asked about again */
  agreed?: Iterable<Pick<LeftItem, 'name' | 'entry'>>;
  /** Keep the notes among those that could have another id, as copies under one */
  copyNotes?: boolean;
  /** At most four times a second */
  onProgress?: (progress: MoveProgress) => void;
  /** The server can't be had, and is asked again after so many seconds. Without them it is being asked */
  onWaiting?: (seconds?: number) => void;
  /** Stops it, and gives nothing up */
  signal?: AbortSignal;
  /** The sync that comes first, and the time. Only a test has its own */
  sync?: () => Promise<unknown>;
  pace?: Pace;
}

export interface Pace {
  now(): number;
  wait(ms: number, signal?: AbortSignal): Promise<void>;
}

/** Something that would be left behind */
export interface LeftItem {
  /** No two have the same */
  name: string;
  /** What the server has under that name now, as a hash. `agreed` is to have it with the name */
  entry: string;
  kind: SealedKind | 'file';
  id: string;
  reason: MoveTrouble;
  field?: string;
  /** Of a file, the name that its note gives it */
  title?: string;
  /** When it was changed, made or deleted */
  date?: string;
  noteId?: string;
  size?: number;
  /** It is a deletion, so its note is gone already */
  isGone?: true;
  /** This device has one that can be read, and sends it once it has joined */
  isHeldHere: boolean;
  /** An earlier state of it goes along */
  hasEarlier?: true;
  /** `copyNotes` keeps it */
  canCopy?: true;
  /** The copy that has it. One of an earlier state isn't named */
  copiedTo?: string;
}

export type MoveStop = JoinStop
  | 'alreadyMoved' // an upgrade of an account that this device is in
  | 'noKey' // the account has no wrapped key, and this device has never synced it, so nothing says that it can read it
  | 'foreignKey' // the account has no wrapped key, and this vault's own opens nothing that the server has
  | 'noGenerationLeft'
  | 'keepsChanging' // another device does, and the move doesn't get any further
  | 'copyIncomplete' // the server lacks something, whatever is sent to it
  | 'tooMuchLeft' // to be named in one request
  | 'notCommitted'; // the server said so, and then that it isn't

/** What the server says to whoever moves an account, or that it can't be had */
type Result =
  /**
   * The account has the new copy. `join` says whether this device is in it. If not, this is to be called again:
   * with this vault's password of now if it says `needsPassword`, and with the account's if it says `wrongPassword`
   */
  | { state: 'done'; join: JoinResult; leftBehind: number; mayHoldOldCopies?: true }
  | { state: 'needsAgreement'; items: LeftItem[] }
  /** Another than was given, as another device has changed it. Everything is kept */
  | { state: 'needsPassword' }
  | { state: 'wrongPassword' }
  | { state: 'inProgress'; device: string | null; lastActivity?: string }
  | { state: 'takenOver'; device: string | null; lastActivity?: string }
  /** The account has something that this version doesn't know */
  | { state: 'updateApp' }
  /** `copyBytes`: what the new copy takes so far */
  | { state: 'overQuota'; copyBytes: number }
  | { state: 'switchedOff' }
  | { state: 'syncIsRunning' }
  | { state: 'stopped'; reason: MoveStop; retryAfterSeconds?: number; error?: unknown };

/**
 * `mayBeDone`: a commit was sent, in this call or before it, and nothing says yet what came of it. Call this
 * again, and it finds out. `MoveRecord.isCommitSent` says the same at any time.
 * `copiedNoteIds`: notes that this call has made or brought up to date, which no list shows yet
 */
export type MoveOutcome = Result & { mayBeDone?: true; copiedNoteIds?: string[] };

// ---------------------------------------------------------------- Limits

/** Requests that fail in a row for something that passes, before the move stops */
const MAX_FAILURES = 10;
/** Commits that are refused in a row, without the copy getting any further */
const MAX_ROUNDS = 10;
/** And in all: what counts as getting further is the server's word */
const MAX_REFUSALS = 100;
/** So often a move is begun again that was lost, or that nobody has the key of */
const MAX_STARTS = 3;
const MAX_TEXTS = 5;
/** A server that fails at taking the key of version 1 isn't waited for any longer, as the move can do without */
const MAX_WRITES = 3;
const RETRY_SECONDS = 60;
const TIMED_OUT_RETRY_SECONDS = 15;
/** An item has at most 1 MiB of them (docs/sync-protocol.md, "Items") */
const MAX_ANCESTORS = 47_662;
/** The server lets another device take over after fifteen */
const KEEP_ALIVE_MS = 10 * 60_000;
const PROGRESS_MS = 250;

const RETRIED: ReadonlySet<StopReason> = new Set<StopReason>(['busy', 'offline', 'timedOut', 'serverError']);

const realPace: Pace = {
  now: () => Date.now(),
  wait: (ms, signal) => new Promise(resolve => {
    const done = () => {
      clearTimeout(timer);
      unsubscribe();
      signal?.removeEventListener('abort', done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    const unsubscribe = keyManager.onLock(done);
    signal?.addEventListener('abort', done);
    if (signal?.aborted) done();
  }),
};

/** Ends the move from wherever it is */
class Ended extends Error {
  constructor(readonly result: Result) {
    super('The move has ended');
  }
}
const stopped = (reason: MoveStop) => new Ended({ state: 'stopped', reason });

// ---------------------------------------------------------------- Running

/** The pending key, which everything that is sent is sealed under */
interface Pending extends StartedMove {
  wrappedPendingKey: string;
  syncKey: Uint8Array;
  keys: SyncKeys;
}

/** What the account is encrypted with now, and the time of its wrapped key */
interface Present {
  /** The text that it was found in, so that it takes long only once */
  wrappedKey: string | null;
  keyUpdatedAt: string | null;
  /** Of an account from before sealed sync */
  masterKey?: Uint8Array;
  /** That is this vault's, and nothing has shown yet that the account has the same */
  isUnproven?: true;
}

interface Run {
  options: MoveOptions;
  pace: Pace;
  asker: Asker & { userId: string };
  /** The same with the person's signal. A commit goes without: whether it was made has to be known */
  server: SealedServer;
  failures: number;
  present: Present | undefined;
  agreed: Set<string>;
  progress: MoveProgress;
  toldAt: number;
  /** When the server last took something */
  activeAt: number;
  copiedNoteIds: string[];
  /** By the id of a note, what its copy was held against in this call */
  copied: Map<string, string>;
  /** What the password that the new key is for opened of this vault as the call began. Null if it wasn't the vault's */
  envelope: Envelope | null;
  /** `isLost`: the answer to a commit of this call was. `isOpen`: one was sent, now or before, and no vault that was read since has said that it wasn't made */
  commits: { isLost: boolean; isOpen?: boolean };
  /** Each key once in a call, with that password */
  wrapped: WrappedOnce;
}

const agreementOn = ({ name, entry }: Pick<LeftItem, 'name' | 'entry'>) => JSON.stringify([name, entry]);

/** The password that the new key is for */
const chosenIn = ({ purpose, password, newPassword }: MoveOptions): string => purpose === 'replaceKey' ? newPassword ?? password : password;

/** A run that has a move */
interface Moving extends Run {
  pending: Pending;
  source: MoveSource;
  cursor: string;
  /** Named by the server as lacking in the copy, where this device's record didn't have them as sent */
  sought: RowName[];
  /** Those of them that were found. Each counts once, or a server could have a move go on for ever */
  found: Set<RowName>;
  hasReadAgain: boolean;
}

/**
 * Move the account that this device is connected to, or go on with that. Call it again after
 * whatever it says, with what it asks for.
 */
export const runMove = (options: MoveOptions): Promise<MoveOutcome> => whileMoving(() => runIt(options));

async function runIt(options: MoveOptions): Promise<MoveOutcome> {
  const copiedNoteIds: string[] = [];
  const commits: Run['commits'] = { isLost: false };
  const result = await resultOf(async () => {
    const run = await startRun(options, copiedNoteIds, commits);
    run.envelope = await envelopeOpenedBy(chosenIn(options));
    requireMasterKey(); // locked, it would open nothing
    // Looked at before the account is read: another window's sync can send it just after that, and then
    // nothing is owed any more, while the key that was read is still under the password before
    const wasOwed = await isKeyOwed();
    let found = await readAccount(run);
    if (found.situation !== 'committed' && !misfitOf(options.purpose, found)) {
      if (options.purpose === 'replaceKey' && (await hasSentOwed(run) || wasOwed)) found = await readAccount(run);
      await openPresent(run, found.vault);
      // So that as little as possible of this device's own is still to go up. It is no reason to stop if that fails
      await (options.sync ?? (() => syncService.syncNow()))().catch(() => {});
    }
    const moved = await alone(() => resultOf(() => move(run)));
    return moved === 'taken' ? { state: 'syncIsRunning' } : moved;
  });
  // The record says it too, but it can be that which can't be read
  const mayBeDone = result.state !== 'done' && (commits.isLost || commits.isOpen || await isUncertain().catch(() => false));
  return { ...result, ...(mayBeDone && { mayBeDone: true }), ...(copiedNoteIds.length > 0 && { copiedNoteIds }) };
}

const isKeyOwed = async (): Promise<boolean> => !!(await syncRepository.getSealedDevice())?.owedKey;

/** A change of the password that the server hasn't heard of goes first, or the one of now would be refused */
async function hasSentOwed(run: Run): Promise<boolean> {
  if (!await isKeyOwed()) return false;
  const { password } = run.options;
  const own = await envelopeOpenedBy(password) ? password : undefined;
  await patiently(run, () => sendOwedKey(run.asker, own)).catch(async (error: unknown) => {
    // The account has another key or password by now. Reading it again says which. As long as it is
    // owed, the account would take the password that was given up, and the new key would be under that
    if (!(error instanceof SealedSyncError) || await isKeyOwed()) throw error;
  });
  return true;
}

const isUncertain = async (): Promise<boolean> => !!(await ownRecord())?.isCommitSent;

async function startRun(options: MoveOptions, copiedNoteIds: string[], commits: Run['commits']): Promise<Run> {
  if (options.signal?.aborted) throw new SealedSyncError('cancelled');
  const { userId, ...asker } = await ownConnection();
  if (!userId) throw stopped('unknownUser');
  const pace = options.pace ?? realPace;
  return {
    options, pace, asker: { ...asker, userId }, server: { ...asker.server, ...(options.signal && { signal: options.signal }) }, failures: 0,
    present: undefined, agreed: new Set([...options.agreed ?? []].map(agreementOn)), progress: { read: 0, sent: 0, files: 0 }, toldAt: -Infinity, activeAt: pace.now(),
    copiedNoteIds, copied: new Map(), envelope: null, commits, wrapped: new Map(),
  };
}

/** Whatever ends a move, as what the person can be told */
async function resultOf(step: () => Promise<Result>): Promise<Result> {
  try {
    return await step();
  } catch (error) {
    if (error instanceof Ended) return error.result;
    if (error instanceof UnknownKind) return { state: 'updateApp' };
    const stop = stopFor(error);
    if (!stop) return { state: 'stopped', reason: 'failed', error };
    switch (stop.reason) {
      case 'overQuota': return { state: 'overQuota', copyBytes: await copyBytes().catch(() => 0) };
      case 'switchedOff': return { state: 'switchedOff' };
      default: return { state: 'stopped', reason: stop.reason, ...(stop.retryAfterSeconds !== undefined && { retryAfterSeconds: stop.retryAfterSeconds }) };
    }
  }
}

const copyBytes = async () => [...(await readAllRows()).values()].reduce((sum, { state, size = 0 }) => sum + (state === 'taken' ? size : 0), 0);

/**
 * Ask, and ask again after a wait for as long as it fails for something that passes. Every request of
 * a move can be sent twice. None is sent once sync is switched off, or this device has left the account.
 */
async function patiently<Of>(run: Run, request: () => Promise<Of>): Promise<Of> {
  const { signal, onWaiting } = run.options;
  for (;;) {
    await requireSyncOn(run.asker);
    try {
      const reply = await request();
      run.failures = 0;
      return reply;
    } catch (error) {
      const stop = error instanceof SealedSyncError ? stopFor(error) : undefined;
      if (!stop || !RETRIED.has(stop.reason) || ++run.failures >= MAX_FAILURES) throw error;
      const seconds = stop.retryAfterSeconds ?? (stop.reason === 'timedOut' ? TIMED_OUT_RETRY_SECONDS : RETRY_SECONDS);
      onWaiting?.(seconds);
      await run.pace.wait(seconds * 1000, signal);
      if (signal?.aborted) throw new SealedSyncError('cancelled');
      onWaiting?.();
    }
  }
}

function tell(run: Run, isLast = false): void {
  const now = run.pace.now();
  if (!run.options.onProgress || (!isLast && now - run.toldAt < PROGRESS_MS)) return;
  run.toldAt = now;
  run.options.onProgress({ ...run.progress });
}

// ---------------------------------------------------------------- Whether this device can

const readAccount = (run: Run): Promise<AccountSituation> => patiently(run, () => readSituation(run.asker));

/** What the account has to be to this device. Anything else ends the move before it starts */
function misfitOf(purpose: MovePurpose, { situation }: AccountSituation): MoveStop | undefined {
  if (situation === (purpose === 'upgrade' ? 'needsUpgrade' : 'current')) return undefined;
  if (situation === 'current') return 'alreadyMoved';
  return situation === 'newAccount' ? 'newAccount' : STOPS[situation];
}

/** See to it that the password opens what the account has now. Nothing is sent before that is known */
async function openPresent(run: Run, vault: Vault | null): Promise<Present> {
  const { options: { purpose, password, newPassword }, asker: { userId } } = run;
  /** The vault's own is no mistake: another device has changed the account's */
  const refuse = async () => new Ended({ state: await envelopeOpenedBy(password) ? 'needsPassword' : 'wrongPassword' });
  const before = run.present;

  if (purpose === 'replaceKey') {
    if (vault?.state !== 'ready') throw stopped('needsKey');
    const { wrappedKey, keyUpdatedAt } = vault;
    // One that this device has sent itself meanwhile, after a change of the password here. The new key
    // then needs a password of its own: one that was chosen, or the changed one, if that is known
    const hasOther = async () => newPassword !== undefined || !!(await syncRepository.getMove())?.owedWrappedKey;
    const isKnown = before && (before.wrappedKey === wrappedKey || (await isOwnText(wrappedKey) && await hasOther()));
    if (!isKnown && !await opensWith(vault, password, userId)) throw await refuse();
    return run.present = { wrappedKey, keyUpdatedAt };
  }

  const wrapped = await oldWrappedKey(run);
  if (!wrapped) {
    // The notes are then under the master key of whoever has synced them
    if (!await envelopeOpenedBy(password)) throw new Ended({ state: 'wrongPassword' });
    if (!(await syncRepository.getMetadata())?.lastSyncAt) throw stopped('noKey');
    return run.present = { wrappedKey: null, keyUpdatedAt: null, masterKey: ownKey().slice() };
  }
  const { blob, updatedAt } = wrapped;
  if (before?.wrappedKey === blob) return run.present = { ...before, keyUpdatedAt: updatedAt };
  if (serverWrappingIterations(wrapped) === null) throw stopped('unreadableKey');
  // Under a password that was given up here, perhaps as it had leaked. The account isn't to have that again
  const isGivenUp = await owesChangeOf(blob);
  if (isGivenUp && !await envelopeOpenedBy(password)) throw new Ended({ state: 'wrongPassword' });
  const masterKey = await unwrapServerBlob(wrapped, password, userId);
  if (masterKey) return run.present = { wrappedKey: blob, keyUpdatedAt: updatedAt, masterKey };
  if (!isGivenUp) throw await refuse();
  return run.present = { wrappedKey: blob, keyUpdatedAt: updatedAt, masterKey: ownKey().slice(), isUnproven: true };
}

/**
 * Whether the server of version 1 still has the key as it was before a change of this vault's password.
 * Of a device that didn't note which one it knew, any counts, as when an unlock finishes the change.
 */
async function owesChangeOf(blob: string): Promise<boolean> {
  const { serverKeyStale, serverKeySeen } = await syncRepository.getMetadata() ?? {};
  return !!serverKeyStale && (serverKeySeen === undefined || serverKeySeen === await hashOf(blob));
}

/**
 * The key of an account from before sealed sync. If a change of this vault's password never got to the
 * server, and it is that password which was given, the change is finished first, as an unlock does it.
 * Otherwise the account would keep the one before for good, which can be why it was changed. If the
 * server doesn't take it, the new copy is to have the vault's password all the same.
 */
async function oldWrappedKey(run: Run): Promise<OldWrappedKey | null> {
  const { asker: { userId }, options: { password } } = run;
  let failures = 0;
  for (let tries = 1; ; tries++) {
    const wrapped = await patiently(run, () => getOldWrappedKey(run.server));
    if (!wrapped || tries > MAX_TEXTS || !(await syncRepository.getMetadata())?.serverKeyStale || !await envelopeOpenedBy(password)) return wrapped;
    if (serverWrappingIterations(wrapped) === null || await unwrapServerBlob(wrapped, password, userId)) return wrapped;
    const isOver = await patiently(run, async () => {
      try {
        await finishPasswordChange(password, wrapped);
      } catch (error) {
        if (!(error instanceof AuthApiError)) throw stopFor(error) ?? new SealedSyncError('offline');
        if ((error.status >= 500 || error.status === 429) && ++failures < MAX_WRITES) throw new SealedSyncError('server_error');
        return error.status !== 409; // it takes none, or another device has just written one
      }
      return false;
    });
    if (isOver) return wrapped;
  }
}

/** This vault's own master key */
function ownKey(): Uint8Array {
  requireMasterKey();
  return keyManager.getMasterKey()!.keyBytes;
}

async function sourceOf(run: Run, vault: Vault, to: SyncKeys): Promise<MoveSource> {
  const ask: Patiently = request => patiently(run, request);
  if (vault.state === 'ready') {
    const opened = await syncRepository.openDevice();
    if (!opened || opened.device.keyId !== vault.keyId) throw new SyncStopped('left');
    return readySource(run.server, { generation: vault.generation, keyId: vault.keyId }, { from: await deriveSyncKeys(opened.syncKey), to }, ask);
  }
  const { masterKey } = run.present!;
  const bytes = [masterKey!, ownKey()];
  const oldKeys = await Promise.all((isSame(bytes[0], bytes[1]) ? bytes.slice(1) : bytes).map(async each => ({
    bytes: each, key: await crypto.subtle.importKey('raw', each as BufferSource, 'AES-GCM', false, ['decrypt']),
  })));
  const knownFiles = (await getDB().getAllKeys(STORES.ATTACHMENTS)).map(String);
  return legacySource(run.server, { oldKeys, knownFiles }, to, ask);
}

const isSame = (one: Uint8Array, other: Uint8Array) => one.length === other.length && one.every((byte, index) => byte === other[index]);

// ---------------------------------------------------------------- From the start to the commit

/** All of it, in this device's turn */
async function move(run: Run): Promise<Result> {
  const { options: { purpose, takeOver = false } } = run;
  let hasLost = false;
  for (let tries = 1; tries <= MAX_STARTS; tries++) {
    // Before anything is thrown away or started, also after a move that was lost
    const found = await readAccount(run);
    const { situation, vault } = found;
    if (situation === 'committed') return finish(run, found);
    const record = await ownRecord();
    const misfit = misfitOf(purpose, found);
    if (misfit || !vault) {
      // Of a server that was put back, or is of another version, this says nothing for good
      if (record && ['needsKey', 'serverEmpty', 'newAccount'].includes(situation)) {
        // It can have been made, and the account have been given another key or been emptied since
        if (record.isCommitSent) run.commits.isOpen = true;
        await discardMove(record.wrappedPendingKey);
      }
      throw stopped(misfit ?? 'oldServer');
    }
    if (vault.move && !vault.move.mine && (record || hasLost) && !(takeOver && tries === 1)) {
      if (record) await discardMove(record.wrappedPendingKey);
      return { state: 'takenOver', ...mover(vault.move) };
    }
    await openPresent(run, vault);
    try {
      const { pending, cursor } = await begin(run, vault, takeOver && tries === 1);
      return await carryOut({
        ...run, pending, cursor, source: await sourceOf(run, vault, pending.keys), sought: [], found: new Set(), hasReadAgain: false,
      });
    } catch (error) {
      const left = error instanceof UnknownKind && await ownRecord();
      if (left) {
        // Another version of the app reads it differently, so it starts afresh
        // But a commit from before can have got there only now, and then the key is the account's
        if (await endIt(run, left.moveId!) === 'lost' && (await readAccount(run)).situation === 'committed') {
          hasLost = true;
          continue;
        }
        await discardMove(left.wrappedPendingKey);
      }
      if (!(error instanceof SealedSyncError)) throw error;
      if (error.reason === 'move_in_progress') return { state: 'inProgress', ...mover(error.details) };
      if (!['move_lost', 'vault_changed', 'update_required'].includes(error.reason)) throw error;
      hasLost = true;
    }
  }
  throw stopped('keepsChanging');
}

/** A move's. A first key is none, and is for `putFirstKey` */
async function ownRecord(): Promise<MoveRecord | undefined> {
  const record = await syncRepository.getMove();
  return record?.purpose === 'firstKey' ? undefined : record;
}

const mover = ({ device, lastActivity }: { device?: string | null; lastActivity?: string }) => ({
  device: device ? shownName(device) || null : null,
  ...(lastActivity !== undefined && !Number.isNaN(Date.parse(lastActivity)) && { lastActivity: new Date(lastActivity).toISOString() }),
});

/** Step 1 to 3: a move of this device's, and the key that belongs to it */
async function begin(run: Run, vault: Vault, takeOver: boolean): Promise<{ pending: Pending; cursor: string }> {
  const { purpose } = run.options;
  // Where the password opened the account's key, it is the right one, whatever became of the notes
  if (purpose === 'upgrade' && (run.present!.wrappedKey === null || run.present!.isUnproven) && !await ownRecord()) {
    const { keys } = await newKey();
    if (!await opensAnything(await sourceOf(run, vault, keys))) throw stopped('foreignKey');
  }
  for (let tries = 1; ; tries++) {
    const started = await patiently(run, () => startMove(run.server, takeOver && tries === 1)).catch((error: unknown) => {
      if (error instanceof SealedSyncError && error.reason === 'bad_request') throw stopped('noGenerationLeft');
      throw error;
    });
    if (started.generation <= vault.generation) throw new SealedSyncError('unreadable_reply');
    run.activeAt = run.pace.now();

    const held = await syncRepository.openMove().catch((error: unknown) => {
      if (error instanceof CryptoError) return null; // damaged, and nothing that was sent opens without it
      throw error;
    });
    if (held && held.record.purpose === purpose && held.record.moveId === started.moveId && held.record.generation === started.generation) {
      const { record: { wrappedPendingKey, cursor = '', isCommitSent }, syncKey } = held;
      // The move is still there, so a commit from an earlier call wasn't made
      if (isCommitSent) await settleCommit(run, wrappedPendingKey);
      return { cursor, pending: { ...started, wrappedPendingKey, syncKey, keys: await deriveSyncKeys(syncKey) } };
    }

    if (await ownRecord() && misfitOf(purpose, await readAccount(run))) {
      // A commit from before got there since the vault was read, and the account has the key that is held here
      await endIt(run, started.moveId);
      throw new SealedSyncError('vault_changed');
    }

    const list = await patiently(run, () => listMove(run.server));
    if (list && list.moveId === started.moveId && list.items.length + list.blobs.length === 0) return { cursor: '', pending: await keepNewKey(run, started) };
    if (tries === MAX_STARTS) throw new SealedSyncError('unreadable_reply');
    // What is there was sealed under a key that nobody has any more
    if (list) await endIt(run, started.moveId);
  }
}

/** It is known that no commit was made, unless the answer to one of this call was lost: that can still get there */
async function settleCommit(run: Run, wrappedPendingKey: string): Promise<void> {
  if (run.commits.isLost) return;
  run.commits.isOpen = false;
  await storeRows(wrappedPendingKey, async (tx, { isCommitSent: _sent, ...record }) => { await putMoveIn(tx, record); });
}

async function newKey() {
  const syncKey = generateSyncKey();
  return { syncKey, keys: await deriveSyncKeys(syncKey) };
}

/** Before anything is sent that only this key opens */
async function keepNewKey(run: Run, started: StartedMove): Promise<Pending> {
  const { syncKey, keys } = await newKey();
  const wrappedPendingKey = await storedKeyOf(syncKey);
  const { moveId, generation } = started;
  await storeFor(run.asker, tx => startMoveIn(tx, {
    wrappedPendingKey, generation, keyId: keys.keyId, purpose: run.options.purpose, moveId, cursor: '', keyUpdatedAt: run.present?.keyUpdatedAt ?? undefined,
  }));
  return { ...started, wrappedPendingKey, syncKey, keys };
}

/** One that is gone already is as good */
async function endIt(run: Run, moveId: string): Promise<'ended' | 'lost'> {
  try {
    await patiently(run, () => endMove(run.server, moveId));
    return 'ended';
  } catch (error) {
    if (error instanceof SealedSyncError && error.reason === 'move_lost') return 'lost';
    throw error;
  }
}

/** Step 4 to 6, until the server has switched, or only the person can go on */
async function carryOut(run: Moving): Promise<Result> {
  let refusals = 0;
  let all = 0;
  const refusedAgain = (reason: MoveStop) => { if (++refusals >= MAX_ROUNDS || ++all >= MAX_REFUSALS) throw stopped(reason); };

  for (let isFirst = true, changedAt: string | undefined; ; isFirst = false) {
    await readOn(run);
    // The account was written to, and this has read that
    if (changedAt !== undefined && run.cursor !== changedAt) refusals = 0;
    changedAt = undefined;
    await askForFiles(run, isFirst);
    if (await hasFoundSought(run)) refusals = 0;
    const copy = await compareCopy(run);
    if (!copy) {
      refusedAgain('copyIncomplete');
      continue;
    }

    const left = leftIn(copy.rows);
    const isAgreed = left.every(([name, row]) => run.agreed.has(agreementOn({ name, entry: entryOf(row) })));
    if (!isAgreed) {
      tell(run, true);
      return { state: 'needsAgreement', items: await listLeft(run, left) };
    }
    await fetchLateFiles(run, copy.rows);
    if (run.options.copyNotes) await makeCopies(run, copy.rows);

    const { wrappedKey } = await textFor(run);
    const { moveId, keys: { keyId } } = run.pending;
    let isSent = false;
    try {
      if (run.options.signal?.aborted) throw new SealedSyncError('cancelled');
      await patiently(run, () => {
        isSent = run.commits.isOpen = true;
        return commitMove(run.asker.server, {
          moveId, keyId, wrappedKey, keyUpdatedAt: run.present!.keyUpdatedAt, items: copy.items, blobs: copy.blobs, readUpTo: run.cursor,
          leftBehind: namesIn(left.map(([name]) => name)),
        }).catch((error: unknown) => {
          if (!isRefusal(error)) run.commits.isLost = true;
          throw error;
        });
      });
    } catch (error) {
      if (!isSent) {
        // It was noted before it was sent, as it has to be, and then never was. If that can't be taken back, it stays in doubt
        await settleCommit(run, run.pending.wrappedPendingKey).catch(() => {});
        throw error;
      }
      if (!isRefusal(error)) return afterLostCommit(run, error, left.length);
      await settleCommit(run, run.pending.wrappedPendingKey);
      switch (error.reason) {
        case 'copy_changed':
          refusedAgain('keepsChanging');
          changedAt = run.cursor;
          break;
        case 'key_changed':
          refusedAgain('keepsChanging');
          await openChangedKey(run);
          break;
        case 'copy_incomplete':
          refusedAgain('copyIncomplete');
          if (error.details.absent) await sendAbsent(run, error.details.absent);
          break;
        case 'too_large':
          throw left.length > 0 ? stopped('tooMuchLeft') : error;
        default:
          // One that it refuses can be there already, if the answer to an earlier one was lost
          if (run.commits.isLost) return afterLostCommit(run, error, left.length);
          throw error;
      }
      continue;
    }
    // Only the vault says that it was made: to believe an answer would be to join with a key that the account doesn't have
    const found = await readAccount(run);
    // Of a server that was put back this says nothing
    if (found.situation === 'oldServer' || found.situation === 'lowerGeneration') throw new SyncStopped(STOPS[found.situation]);
    if (found.situation !== 'committed') {
      await settleCommit(run, run.pending.wrappedPendingKey);
      throw stopped('notCommitted');
    }
    tell(run, true);
    return finish(run, found, { leftBehind: left.length, isConfirmed: true });
  }
}

/** Whether the server said no. After any other failure of a commit it can have made it */
const isRefusal = (error: unknown): error is SealedSyncError => {
  if (!(error instanceof SealedSyncError) || ['cancelled', 'unreadable_reply', 'reply_too_large'].includes(error.reason)) return false;
  const stop = stopFor(error);
  return !stop || !RETRIED.has(stop.reason);
};

/** The commit was sent, and that is as much as is known, and as the record says. The vault says more, if it can be had */
async function afterLostCommit(run: Moving, error: unknown, leftBehind: number): Promise<Result> {
  let found: AccountSituation;
  try {
    await requireSyncOn(run.asker);
    found = await readSituation(run.asker);
  } catch {
    throw error;
  }
  if (found.situation !== 'committed') throw error;
  tell(run, true);
  return finish(run, found, { leftBehind, isOwnCommit: true });
}

/** Another wrapping of the same key. Whoever wrote it, what was sent is still good */
async function openChangedKey(run: Moving): Promise<void> {
  const found = await readAccount(run);
  if (misfitOf(run.options.purpose, found)) throw new SealedSyncError('move_lost'); // for the account to be looked at afresh
  try {
    await openPresent(run, found.vault);
  } catch (error) {
    // It was right when the move began
    throw error instanceof Ended && error.result.state === 'wrongPassword' ? new Ended({ state: 'needsPassword' }) : error;
  }
}

/**
 * What the new copy's key is given to the account as. One under this vault's password is known
 * again from here on. If that was changed since the move began, what it owes the key goes instead,
 * but not in place of a password that never was this vault's: the person named that for the account.
 */
async function textFor(run: Moving): Promise<CommitText> {
  const { asker, options, pending, present, envelope, wrapped } = run;
  const isChosen = options.purpose === 'replaceKey' && options.newPassword !== undefined;
  const isAccounts = !envelope && (isChosen || !await isOwnText(present!.wrappedKey ?? ''));
  for (let tries = 1; tries <= MAX_TEXTS; tries++) {
    const owed = isAccounts ? undefined : (await syncRepository.getMove())?.owedWrappedKey;
    const text: CommitText = owed !== undefined ? { wrappedKey: owed, isOwed: true, envelope: null }
      : { wrappedKey: (await wrapOnce(wrapped, pending, chosenIn(options), asker.userId)).wrappedKey, isOwed: false, envelope };
    if (await keepCommitText(asker, pending.wrappedPendingKey, text, present!.keyUpdatedAt)) return text;
    if (owed === undefined && !(await syncRepository.getMove())?.owedWrappedKey) break;
  }
  throw new Ended({ state: 'needsPassword' });
}

// ---------------------------------------------------------------- Reading and sending

async function readOn(run: Moving): Promise<void> {
  if (run.cursor === '') Object.assign(run.progress, { read: 0, of: undefined });
  await keepAlive(run);
  for await (const page of pagesAfter(run.source, run.cursor)) {
    run.progress.read += page.counted;
    if (page.remaining !== undefined) run.progress.of = run.progress.read + page.remaining;
    if (page.items.length > 0 || page.nextCursor !== run.cursor) await takePage(run, page.items, page.nextCursor);
    run.cursor = page.nextCursor;
    tell(run);
    await keepAlive(run);
  }
}

/** The server takes a move for abandoned that it hears nothing of */
async function keepAlive(run: Moving): Promise<void> {
  if (run.pace.now() - run.activeAt < KEEP_ALIVE_MS) return;
  const { moveId } = await patiently(run, () => startMove(run.server, false));
  if (moveId !== run.pending.moveId) throw new SealedSyncError('move_lost');
  run.activeAt = run.pace.now();
}

/**
 * Send what a page has. All of it is named in the record before that, and the record says what became
 * of each before the cursor goes past it.
 * @param nextCursor - Where the next page starts. Without it, these were asked for by their names
 */
async function takePage(run: Moving, items: SourceItem[], nextCursor?: string): Promise<void> {
  const { wrappedPendingKey } = run.pending;
  const named = new Map<RowName, MoveItem>();
  const namedBy = new Map<string, SourceItem[]>();
  for (const item of items) {
    const { kind, id, noteId, files } = item;
    named.set(rowName(kind, id), { state: 'named', ...(noteId !== undefined && { noteId }) });
    for (const file of files) {
      named.set(rowName('file', file), { state: 'named', noteId: noteId ?? id });
      namedBy.set(file, [...namedBy.get(file) ?? [], item]);
    }
  }
  const before = await readRows(named.keys());
  const unknown = [...named].filter(([name]) => !before.has(name));
  if (unknown.length > 0) await nameRows(wrappedPendingKey, new Map(unknown));

  // Of two with one name the last counts
  const settled = await sendItems(run, [...new Map(items.map(item => [rowName(item.kind, item.id), item])).values()], before);
  for (const name of named.keys()) {
    const [kind, id] = partsOf(name);
    if (kind !== 'file' || before.get(name)?.state === 'taken') continue;
    await settleFile(run, id, before.get(name) ?? named.get(name)!, async () => {
      for (const item of namedBy.get(id)!) {
        const title = await item.nameOfFile(id);
        if (title !== undefined) return title;
      }
      return undefined;
    });
  }
  await settleRows(wrappedPendingKey, settled, nextCursor);
}

async function sendItems(run: Moving, items: SourceItem[], before: ReadonlyMap<RowName, MoveItem>): Promise<Map<RowName, MoveItem>> {
  const settled = new Map<RowName, MoveItem>();
  const sources = new Map(items.map(item => [rowName(item.kind, item.id), item]));
  const cannot = async (name: RowName, { reason, field }: Trouble, more: Partial<MoveItem> = {}) => {
    const { noteId, isGone, about, entry } = sources.get(name)!;
    const { state, hasEarlier, copiedTo, copiedFrom, copiedAs, copyLacks } = before.get(name) ?? {} as Partial<MoveItem>;
    const told = await aboutRow(await about());
    settled.set(name, {
      state: 'cannotConvert', reason, entry: await entry(), ...(field !== undefined && { field }), ...(noteId !== undefined && { noteId }), ...(isGone && { gone: true }),
      ...((state === 'taken' || hasEarlier) && { hasEarlier: true }), ...(told && { about: told }),
      ...(copiedTo !== undefined && { copiedTo, copiedFrom, copiedAs }), ...(copyLacks && { copyLacks }), ...more,
    });
  };

  const sealed = await Promise.all(items.map(async item => ({ name: rowName(item.kind, item.id), result: await item.seal() })));
  const toSend: SealedItem[] = [];
  for (const { name, result } of sealed) {
    if (result.ok) toSend.push(result.item);
    else await cannot(name, result.trouble, result.canCopy && { canCopy: true });
  }

  const taken = (sent: SealedItem[]) => {
    run.activeAt = run.pace.now();
    for (const { kind, id, noteId, rev, gone, ...rest } of sent) {
      const name = rowName(kind, id);
      if (!settled.has(name)) run.progress.sent++;
      const { copyLacks } = before.get(name) ?? {};
      settled.set(name, {
        state: 'taken', rev, size: countedSize({ kind, id, noteId, rev, gone, ...rest }), ...(noteId !== null && { noteId }), ...(gone && { gone }), ...(copyLacks && { copyLacks }),
      });
    }
    tell(run);
  };
  const send = async (some: SealedItem[]) => {
    if (some.length === 0) return [];
    await keepAlive(run);
    return patiently(run, () => putMoveItems(run.server, run.pending.moveId, some, taken));
  };
  for (const { item, reason } of await send(toSend)) {
    const why = reason === 'too_large' ? await sendShortened(item, send) : reason;
    if (why) await cannot(rowName(item.kind, item.id), { reason: why === 'too_large' ? 'tooLarge' : 'refused' }, { size: countedSize(item) });
  }
  return settled;
}

/**
 * Send an item that is too large by itself with as many of its ancestors as the server takes. The oldest,
 * at the end, are the least loss. No reply says how many that is, so it is found by halves.
 * @returns Why it isn't taken with none of them either
 */
async function sendShortened(item: SealedItem, send: (some: SealedItem[]) => Promise<RefusedItem[]>): Promise<RefusedItem['reason'] | undefined> {
  if (item.ancestors.length === 0) return 'too_large';
  const refusalWith = async (count: number) => (await send([{ ...item, ancestors: item.ancestors.slice(0, count) }]))[0]?.reason;
  // The rest is only worth the asking if it is taken with none
  const refusal = await refusalWith(0);
  if (refusal) return refusal;
  for (let [taken, refused] = [0, Math.min(item.ancestors.length, MAX_ANCESTORS + 1)]; taken + 1 < refused;) {
    const middle = Math.floor((taken + refused) / 2);
    if (await refusalWith(middle)) refused = middle;
    else taken = middle;
  }
  return undefined;
}

/**
 * Fetch a file and send it, and store what became of it at once: it is the longest that anything takes. One at a time, as they can be large
 * @param nameOf - What a note calls it
 */
async function settleFile(run: Moving, id: string, before: MoveItem, nameOf?: () => Promise<string | undefined>): Promise<void> {
  const { noteId, about } = before;
  const row: MoveItem = { ...await sendFile(run, id), ...(noteId !== undefined && { noteId }) };
  if (row.state !== 'taken') {
    // It can arrive later, and not be movable then
    const title = about === undefined ? await nameOf?.() : undefined;
    const told = about ?? (title === undefined ? undefined : await aboutRow({ title }));
    if (told !== undefined) row.about = told;
  }
  if (row.state === before.state && row.reason === before.reason && row.entry === before.entry && row.about === before.about) return;
  await settleRows(run.pending.wrappedPendingKey, new Map([[rowName('file', id), row]]));
}

async function sendFile(run: Moving, id: string): Promise<MoveItem> {
  await keepAlive(run);
  let found: SourceFile | null = null;
  try {
    found = await run.source.file(id);
    if (!found) return { state: 'absent' };
    const { sealed } = found;
    await keepAlive(run);
    await patiently(run, () => putMoveBlob(run.server, run.pending.moveId, id, sealed));
  } catch (error) {
    const trouble = troubleOf(error);
    if (!trouble) throw error;
    const entry = error instanceof UnmovableFile ? error.entry : await found?.entry();
    return { state: 'cannotConvert', ...trouble, ...(entry !== undefined && { entry }), ...(found && { size: found.sealed.length }) };
  }
  run.activeAt = run.pace.now();
  run.progress.files++;
  tell(run);
  return { state: 'taken', size: found.sealed.length };
}

/** What only says something of the file itself */
function troubleOf(error: unknown): Trouble | undefined {
  if (error instanceof UnmovableFile) return error.trouble;
  if (!(error instanceof SealedSyncError)) return undefined;
  switch (error.reason) {
    case 'too_large': return { reason: 'tooLarge' };
    case 'bad_request': return { reason: 'refused' };
    case 'cannot_ask': return { reason: 'badId', field: 'id' };
    default: return undefined;
  }
}

/** Step 6.2: files that the server didn't have can have arrived. Once in a call also those that couldn't be moved */
async function askForFiles(run: Moving, isFirst: boolean): Promise<void> {
  for (const [name, row] of await readAllRows()) {
    const [kind, id] = partsOf(name);
    if (kind === 'file' && (row.state === 'absent' || row.state === 'named' || (isFirst && row.state === 'cannotConvert'))) await settleFile(run, id, row);
  }
}

// ---------------------------------------------------------------- What the new copy has

interface Copy {
  /** How many it holds, by its own list */
  items: number;
  blobs: number;
  rows: Map<RowName, MoveItem>;
}

/**
 * Step 6.3: hold the list of the new copy against the record, and send what isn't there.
 * @returns Nothing if anything was missing: it has to be looked at again
 */
async function compareCopy(run: Moving): Promise<Copy | undefined> {
  const { moveId } = run.pending;
  const listed = new Map<RowName, string | undefined>();
  const rows = await readAllRows();
  const on = leadingOn();
  const limit = itemsAtMost(rows.size);
  let after: string | undefined;
  let read = 0;
  do {
    const page = await patiently(run, () => listMove(run.server, after));
    if (page?.moveId !== moveId) throw new SealedSyncError('move_lost');
    read += page.items.length + page.blobs.length;
    if (read > limit) throw new SealedSyncError('unreadable_reply');
    for (const { kind, id, rev } of page.items) listed.set(rowName(kind, id), rev);
    for (const id of page.blobs) listed.set(rowName('file', id), undefined);
    after = page.after === null ? undefined : on(page.after);
  } while (after !== undefined);

  // Named before it was sent, all of it. So a part of the record is lost, and what else it had can't be known
  const isLost = !run.hasReadAgain && [...listed.keys()].some(name => !rows.has(name));
  const missing = [...rows].filter(([name, { state, rev }]) => state === 'taken' && (!listed.has(name) || listed.get(name) !== rev)).map(([name]) => partsOf(name));
  const files = missing.filter(([kind]) => kind === 'file');
  const items = missing.filter(([kind]) => kind !== 'file').map(([kind, id]) => ({ kind, id }));
  for (const [, id] of files) await settleFile(run, id, { ...rows.get(rowName('file', id)), state: 'named' });
  // A stop can leave one named with nothing said of what became of it. After the last page that is for good
  const unsettled = [...rows].filter(([name, { state }]) => state === 'named' && partsOf(name)[0] !== 'file').map(([name]) => partsOf(name)).map(([kind, id]) => ({ kind, id }));
  const isGone = run.hasReadAgain && !run.source.item;
  if (unsettled.length > 0 && isGone) {
    await settleRows(run.pending.wrappedPendingKey, new Map(unsettled.map(({ kind, id }) => [rowName(kind, id), { ...rows.get(rowName(kind, id)), state: 'absent' }])));
  }
  const toAsk = [...items, ...(isGone ? [] : unsettled)];
  if (isLost || (toAsk.length > 0 && !run.source.item)) run.hasReadAgain = true;
  if (toAsk.length > 0 || isLost) await sendAgain(run, isLost ? [] : toAsk, isLost);
  if (missing.length > 0 || unsettled.length > 0 || isLost) return undefined;

  // A server that refuses whatever it is sent says nothing of what it was sent
  const states = [...rows.values()];
  if (states.some(({ reason }) => reason === 'refused') && !states.some(({ state }) => state === 'taken')) throw new SealedSyncError('unreadable_reply');
  const blobs = [...listed.keys()].filter(name => partsOf(name)[0] === 'file').length;
  return { items: listed.size - blobs, blobs, rows };
}

/** Ask for items by their names, or read everything again where the server can't be asked that */
async function sendAgain(run: Moving, names: HeldName[], isAll = false): Promise<void> {
  const { item } = run.source;
  if (isAll || !item) {
    run.cursor = '';
    await settleRows(run.pending.wrappedPendingKey, new Map(), '');
    return;
  }
  for (let at = 0; at < names.length; at += 100) {
    const found = await Promise.all(names.slice(at, at + 100).map(async ({ kind, id }) => ({ kind, id, held: await askFor(item, kind, id) })));
    await takePage(run, found.flatMap(({ held }) => held ? [held] : []));
    // The server has it no more, so the copy needn't
    const gone = found.filter(({ held }) => !held).map(({ kind, id }) => rowName(kind, id));
    const known = await readRows(gone);
    await settleRows(run.pending.wrappedPendingKey, new Map([...known].map(([name, row]) => [name, { ...row, state: 'absent' as const }])));
  }
}

/** A name that can't be asked for is as good as none */
const askFor = (item: NonNullable<MoveSource['item']>, kind: string, id: string) => item(kind, id).catch((error: unknown) => {
  if (error instanceof SealedSyncError && error.reason === 'cannot_ask') return null;
  throw error;
});

/** Send what the server says that the vault has and the copy hasn't. This device's record was wrong then, or nothing names it */
async function sendAbsent(run: Moving, { items, blobs }: { items: HeldName[]; blobs: string[] }): Promise<void> {
  const names = [...items.map(({ kind, id }) => rowName(kind, id)), ...blobs.map(id => rowName('file', id))];
  const before = await readRows(names);
  run.sought = names.filter(name => !['taken', 'cannotConvert'].includes(before.get(name)?.state ?? ''));
  const unnamed = blobs.map(id => rowName('file', id)).filter(name => !before.has(name));
  if (unnamed.length > 0) await nameRows(run.pending.wrappedPendingKey, new Map(unnamed.map(name => [name, { state: 'named' }])));
  for (const id of blobs) await settleFile(run, id, { ...before.get(rowName('file', id)), state: 'named' });
  if (items.length > 0) await sendAgain(run, items);
}

/** Whether any of it was there, so that the copy has got further */
async function hasFoundSought(run: Moving): Promise<boolean> {
  const rows = await readRows(run.sought);
  const { size } = run.found;
  for (const [name, { state }] of rows) if (state === 'taken' || state === 'cannotConvert') run.found.add(name);
  run.sought = [];
  return run.found.size > size;
}

// ---------------------------------------------------------------- What is left behind

/** Everything that couldn't be converted, but for the versions of a deleted note, which go with it */
const leftIn = (rows: ReadonlyMap<RowName, MoveItem>): [RowName, MoveItem][] => [...rows].filter(([name, { state, noteId }]) =>
  state === 'cannotConvert' && !(partsOf(name)[0] === 'version' && noteId !== undefined && rows.get(rowName('note', noteId))?.gone && rows.get(rowName('note', noteId))?.state === 'taken'));

/** As the person is asked about it. Of a file that can't be fetched there is no more to tell it by than why */
const entryOf = ({ entry, reason }: MoveItem): string => entry ?? reason ?? '';

function namesIn(names: RowName[]): MoveCommit['leftBehind'] {
  const parts = names.map(partsOf);
  return {
    items: parts.filter(([kind]) => kind !== 'file').map(([kind, id]) => ({ kind, id })),
    blobs: parts.filter(([kind]) => kind === 'file').map(([, id]) => id),
  };
}

async function listLeft(run: Moving, left: [RowName, MoveItem][]): Promise<LeftItem[]> {
  const items: LeftItem[] = [];
  for (const [name, row] of left) {
    const [kind, id] = partsOf(name);
    const { field, noteId, size, gone, hasEarlier, canCopy, copiedTo, copiedFrom, reason = 'unreadable' } = row;
    const isCopied = copiedTo !== undefined && (kind !== 'note' || copiedFrom === row.entry);
    items.push({
      name, entry: entryOf(row), kind, id, reason, ...await openAbout(row), isHeldHere: !gone && await isHeldHere(run, kind, id, reason),
      ...(field !== undefined && { field }), ...(noteId !== undefined && { noteId }), ...(size !== undefined && { size }), ...(gone && { isGone: true }),
      ...(hasEarlier && { hasEarlier }), ...(canCopy && { canCopy }), ...(isCopied && { copiedTo }),
    });
  }
  return items;
}

/** Whether this vault has one that a sealed account could take */
async function isHeldHere({ pending: { keys } }: Moving, kind: SealedKind | 'file', id: string, reason: MoveTrouble): Promise<boolean> {
  if (reason === 'tooLarge' || reason === 'refused') return false; // as this one would be
  const db = getDB();
  try {
    switch (kind) {
      case 'note': {
        const note = await db.get(STORES.NOTES, id);
        return !!note && !!await sealBody(await bodyOfNote(note, keys), keys);
      }
      case 'version': {
        const version = await db.get(STORES.NOTE_VERSIONS, id);
        return !!version && !!await sealBody(await bodyOfVersion(version, keys), keys);
      }
      case 'search': {
        const search = await db.get(STORES.SAVED_SEARCHES, id);
        return !!search && !!await sealBody(await bodyOfSearch(search, keys), keys);
      }
      case 'file': {
        const stored = await db.get(STORES.ATTACHMENTS, id);
        return !!stored && !!await sealFile(id, stored, keys);
      }
    }
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------- Copies of notes that can't be taken as they are

/**
 * Keep a note that no sealed account can have, for its id or those of its files, as another note of
 * this vault, with its history and files, as the server has them. It goes up with everything else that
 * is new here. The ids follow from the old ones and from what is in the note, so a state of it is
 * copied once, whatever comes in between.
 *
 * Until the commit a copy follows its note: each time that the server has another state of that, the
 * copy is brought up to date. One that somebody has touched meanwhile stays, and the new state is
 * copied beside it.
 */
async function makeCopies(run: Moving, rows: ReadonlyMap<RowName, MoveItem>): Promise<void> {
  const history = new Map<string, [RowName, MoveItem][]>();
  for (const [name, row] of rows) {
    if (partsOf(name)[0] !== 'version' || row.noteId === undefined || row.state === 'absent') continue;
    history.set(row.noteId, [...history.get(row.noteId) ?? [], [name, row]]);
  }
  const wanted = new Set<string>();
  for (const [name, { state, canCopy, entry, copiedTo, copiedFrom }] of rows) {
    if (state !== 'cannotConvert' || !canCopy) continue;
    const [, id] = partsOf(name);
    const versions = history.get(id) ?? [];
    const isCopied = copiedTo !== undefined && copiedFrom === entry && versions.every(([, version]) => version.copiedTo === copiedTo);
    // A version that can't be copied is no reason to try for ever
    const has = JSON.stringify([entry, versions.map(([version]) => version).sort()]);
    if (!isCopied && run.copied.get(id) !== has) wanted.add(id);
    run.copied.set(id, has);
  }
  if (wanted.size === 0) return;

  const notes = new Map<string, SourceItem>();
  const versions = new Map<string, SourceItem[]>();
  await keepAlive(run);
  for await (const { items } of pagesAfter(run.source, '')) {
    for (const item of items) {
      if (item.kind === 'note' && !item.isGone && wanted.has(item.id)) notes.set(item.id, item);
      if (item.kind === 'version' && wanted.has(item.noteId!)) versions.set(item.noteId!, [...versions.get(item.noteId!) ?? [], item]);
    }
    await keepAlive(run);
  }
  for (const [id, item] of notes) await keepCopy(run, item, versions.get(id) ?? []);
}

/**
 * A file can get to the server after its note was copied. It goes up under its own id, which the copy
 * doesn't name, so the copy gets it before the commit: afterwards nobody can ask for it any more.
 */
async function fetchLateFiles(run: Moving, rows: ReadonlyMap<RowName, MoveItem>): Promise<void> {
  for (const [name, row] of rows) {
    if (!row.copyLacks) continue;
    const copyLacks: typeof row.copyLacks = [];
    for (const lack of row.copyLacks) {
      if (await getDB().getKey(STORES.NOTES, lack.noteId) === undefined) continue; // the person has deleted the copy
      const isAbsent = rows.get(rowName('file', lack.from))?.state === 'absent'; // as the server has just said
      if (isAbsent || !await keepFile(run, lack.from, lack.to)) copyLacks.push(lack);
    }
    if (copyLacks.length < row.copyLacks.length) await settleRows(run.pending.wrappedPendingKey, new Map([[name, { ...row, copyLacks }]]));
  }
}

/** What tells whether somebody has touched a copy: every save of a note moves its date or its hash */
const markOf = ({ modifiedAt, contentHash }: Note) => JSON.stringify([Date.parse(asTimestampString(modifiedAt)), contentHash]);

async function keepCopy(run: Moving, source: SourceItem, versions: SourceItem[]): Promise<void> {
  const name = rowName('note', source.id);
  const entry = await source.entry();
  for (let isKept = false; !isKept;) {
    const { copiedTo, copiedFrom, copiedAs } = (await readRows([name])).get(name) ?? {};
    const held = copiedTo === undefined ? undefined : await getDB().get(STORES.NOTES, copiedTo);
    const isCurrent = copiedTo !== undefined && copiedFrom === entry;
    const isBehind = !isCurrent && !!held && markOf(held) === copiedAs;

    const copy = await source.copy!(isCurrent || isBehind ? copiedTo : undefined);
    if (!copy) return;
    const body = copy.body as NoteBody;
    const history = (await Promise.all(versions.map(async version => ({ name: rowName('version', version.id), copy: await version.copy!(body.id) }))))
      .flatMap(({ name: of, copy: made }) => made ? [{ name: of, copy: made }] : []);
    const made = await noteFrom(body, held);
    const note = isBehind ? madeOver(held, made) : { ...made, needsSync: true };
    const kept = await Promise.all(history.map(async version => {
      const row = await versionFrom(version.copy.body as VersionBody);
      // A device that takes the move over would make another under its own key, and the history would have the version twice.
      // Without one, each makes the same once the account has its key
      return { ...version, row: version.copy.lacksHash ? { ...row, contentHash: undefined } : row };
    }));
    const files = new Map([copy, ...history.map(version => version.copy)].flatMap(each => each.files.map(({ from, to }) => [to, from])));
    const fetched: string[] = [];
    const lacks: { from: string; to: string; noteId: string }[] = [];
    for (const [to, from] of files) {
      if (await keepFile(run, from, to)) fetched.push(to);
      else lacks.push({ from, to, noteId: body.id });
    }

    isKept = await writeTogether([STORES.NOTES, STORES.NOTE_VERSIONS, STORES.DELETIONS, STORES.ATTACHMENTS, STORES.SEALED_MOVE], async tx => {
      // Nothing names them until now, so they can have been cleared away
      const stored = await Promise.all(fetched.map(file => tx.objectStore(STORES.ATTACHMENTS).getKey(file)));
      if (stored.some(key => key === undefined)) return false;
      const now = await tx.objectStore(STORES.NOTES).get(body.id);
      if (isBehind && !(now && isSameSave(now, held))) return false; // somebody has touched it just now
      const isNew = !now && !isCurrent && await tx.objectStore(STORES.DELETIONS).getKey(body.id) === undefined;
      if (isNew || isBehind) await tx.objectStore(STORES.NOTES).put(note);
      if (isNew || now) for (const version of kept) await keepVersion(tx, version.row, version.copy.otherKey!);

      const rows = tx.objectStore(STORES.SEALED_MOVE);
      for (const each of [name, ...history.map(version => version.name)]) {
        const row = await rows.get(moveItemKey(...partsOf(each))) as MoveItem | undefined;
        if (!row) continue;
        const copyLacks = each === name ? [...(row.copyLacks ?? []).filter(({ noteId }) => noteId !== body.id), ...lacks] : [];
        await putRow(tx, each, {
          ...row, copiedTo: body.id, ...(each === name && !isCurrent && { copiedFrom: entry, copiedAs: markOf(note) }), ...(copyLacks.length > 0 && { copyLacks }),
        });
      }
      return true;
    });
    if (isKept && !run.copiedNoteIds.includes(body.id)) run.copiedNoteIds.push(body.id);
  }
}

/** A later state of a note in place of the copy of an earlier one, as a change to that */
function madeOver(held: Note, made: Note): Note {
  const { contentHash, parentHash, hashChain, serverHash, needsSync } = held;
  const note: Note = { ...made, contentHash, parentHash, hashChain, serverHash, needsSync, version: Math.max(held.version, made.version) };
  applyContentHash(note, made.contentHash!);
  note.needsSync = true;
  return note;
}

/** Add a version to a copy, unless it is there. A sync of the copy can have given its number to another */
async function keepVersion(tx: Pick<IDBPTransaction<JotteryDB, ['note_versions'], 'readwrite'>, 'objectStore'>, version: NoteVersion, otherKey: string): Promise<void> {
  const store = tx.objectStore(STORES.NOTE_VERSIONS);
  const timeOf = ({ createdAt }: NoteVersion) => Date.parse(asTimestampString(createdAt));
  const held = await store.get(version.versionKey);
  if (!held) await store.put(version);
  else if ((!version.contentHash || held.contentHash !== version.contentHash) && timeOf(held) !== timeOf(version) && !await store.getKey(otherKey)) await store.put({ ...version, versionKey: otherKey });
}

/** @returns Whether this vault has it now. The server can have lost it */
async function keepFile(run: Moving, from: string, to: string): Promise<boolean> {
  if (await getDB().getKey(STORES.ATTACHMENTS, to) !== undefined) return true;
  await keepAlive(run);
  const bytes = await run.source.openFile!(from).catch((error: unknown) => {
    if (error instanceof UnmovableFile) return null;
    throw error;
  });
  if (!bytes) return false;
  const encrypted = await cryptoService.encryptBinary(bytes.buffer as ArrayBuffer, requireMasterKey());
  await getDB().put(STORES.ATTACHMENTS, new TextEncoder().encode(JSON.stringify(encrypted)).buffer as ArrayBuffer, to);
  return true;
}

// ---------------------------------------------------------------- Once it is committed

/**
 * The account has the key that this device made. Nothing is given up from here on: the key is tried
 * with the password, and this device joins with it. Whatever keeps it from that, the account has moved.
 * @param isConfirmed - The server answered the commit, so the copies from before are deleted too
 * @param isOwnCommit - It was this call's, so its password was right
 */
async function finish(
  run: Run, found: AccountSituation, { leftBehind: known, isConfirmed = false, isOwnCommit = isConfirmed }: { leftBehind?: number; isConfirmed?: boolean; isOwnCommit?: boolean } = {}
): Promise<Result> {
  const record = await syncRepository.getMove();
  const { vault } = found;
  if (!record || vault?.state !== 'ready' || vault.generation !== record.generation) throw new SealedSyncError('unreadable_reply');
  // Found again, after its answer was lost or the app was closed: the record still has what it left
  const leftBehind = known ?? await countLeft();
  const mayHoldOldCopies = record.purpose === 'replaceKey' && !isConfirmed && !await commitAgain(run, record, vault.wrappedKey);
  let joined: JoinResult;
  try {
    joined = await joinMoved(run, found, isOwnCommit);
  } catch (error) {
    const stop = stopFor(error);
    joined = {
      state: 'stopped', reason: stop?.reason ?? 'failed', isIn: await syncRepository.isJoined(), ...(await syncRepository.getMove() && { hasOwnKey: true }),
      ...(stop?.retryAfterSeconds !== undefined && { retryAfterSeconds: stop.retryAfterSeconds }), ...(!stop && { error }),
    };
  }
  return { state: 'done', join: joined, leftBehind, ...(mayHoldOldCopies && { mayHoldOldCopies: true }) };
}

async function joinMoved(run: Run, found: AccountSituation, isOwnCommit: boolean): Promise<JoinResult> {
  const { asker, envelope, wrapped } = run;
  const chosen = chosenIn(run.options);
  let made: Awaited<ReturnType<typeof settleOwnKey>>;
  try {
    made = await patiently(run, () => settleOwnKey(asker, chosen, found, wrapped));
  } catch (error) {
    if (!(error instanceof CryptoError)) throw error;
    return join(chosen, inThisTurn); // the key that is stored here is damaged, and the account's is the same
  }
  if (made.isStored) {
    const joined = await joinWith(made, chosen, inThisTurn);
    if (joined.state !== 'needsPassword') return joined;
  } else if (!made.needsPassword) {
    throw new SyncStopped('moving');
  }
  const isIn = await syncRepository.isJoined();
  // It was this vault's, and has been changed since. What the account has can be under the new one already, and only that says so
  if (envelope && !await envelopeOpenedBy(chosen) && !(await syncRepository.getMove())?.owedWrappedKey) return { state: 'needsPassword', isIn, hasOwnKey: true };
  // Typed now, for a commit from before, and it opens neither the account's key nor this vault
  if (!made.isStored && !envelope && !isOwnCommit) return { state: 'wrongPassword', isIn, hasOwnKey: true };
  // Under a password that isn't this vault's. That stays, and this device remembers that they differ
  return joinWithOwnKey(inThisTurn);
}

/** The same commit once more, for the server to finish deleting. It knows it by its key */
async function commitAgain({ asker }: Run, { moveId = '', keyId, generation }: MoveRecord, wrappedKey: string): Promise<boolean> {
  try {
    const said = await commitMove(asker.server, { moveId, keyId, wrappedKey, keyUpdatedAt: null, items: 0, blobs: 0, readUpTo: '', leftBehind: { items: [], blobs: [] } });
    return said.generation === generation;
  } catch {
    return false;
  }
}

/** How much a move that is stored here leaves behind. As this device joins, that is forgotten */
export const countLeft = async (): Promise<number> => leftIn(await readAllRows()).length;

// ---------------------------------------------------------------- Giving up

export type GaveUp =
  /** The account is as it was, and nothing of the move is left here */
  | { state: 'gaveUp' }
  /** It had gone through, so there is nothing to give up. `runMove` finishes it */
  | { state: 'committed' }
  | { state: 'syncIsRunning' }
  /** `mayBeDone`: as with `runMove` */
  | { state: 'stopped'; reason: MoveStop; retryAfterSeconds?: number; error?: unknown; mayBeDone?: true };

/**
 * End a move and delete its copy. A `runMove` that is under way has to be stopped first. This can be
 * stopped too, and then nothing is forgotten here.
 * @param moveId - As the record has it
 */
export async function giveUpMove(moveId: string, options: Pick<MoveOptions, 'signal' | 'onWaiting' | 'pace'> = {}): Promise<GaveUp> {
  const result = await whileMoving(() => alone(async (): Promise<GaveUp> => {
    try {
      const run = await startRun({ purpose: 'upgrade', password: '', ...options }, [], { isLost: false });
      run.asker = { ...run.asker, server: run.server };
      // A commit can have been sent, and its reply lost
      const isCommitted = async () => (await readAccount(run)).situation === 'committed';
      if (await isCommitted()) return { state: 'committed' };
      if (await endIt(run, moveId) === 'lost' && await isCommitted()) return { state: 'committed' };
      const record = await ownRecord();
      if (record?.moveId === moveId) await discardMove(record.wrappedPendingKey);
      return { state: 'gaveUp' };
    } catch (error) {
      if (error instanceof Ended && error.result.state === 'stopped') return error.result;
      const stop = stopFor(error);
      return { state: 'stopped', reason: stop?.reason ?? 'failed', ...(stop?.retryAfterSeconds !== undefined && { retryAfterSeconds: stop.retryAfterSeconds }), ...(!stop && { error }) };
    }
  }));
  if (result === 'taken') return { state: 'syncIsRunning' };
  return result.state === 'stopped' && await isUncertain() ? { ...result, mayBeDone: true } : result;
}
