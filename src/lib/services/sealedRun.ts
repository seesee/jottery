/**
 * One sync of a sealed account: what it was started with, what it has found so far, why it can
 * stop, and the one way in which it stores anything.
 *
 * Between any two requests or transactions the app may change a note, lock, or leave the
 * account. So a sync keeps nothing for true: each transaction reads again what it goes by.
 */

import type { IDBPIndex, IDBPObjectStore, IDBPTransaction, IndexNames } from 'idb';
import { AppError, ApplicationLockedError } from '../errors';
import type { HeldBackItem, SealedKind, SealedSyncRecord, SyncMetadata, UnverifiedItem } from '../types';
import { readTogether, STORES, writeTogether, type JotteryDB } from './db';
import { keyManager } from './keyManager';
import { getVault, SealedSyncError, type SealedServer, type SealedSyncReason, type VaultRef } from './sealedClient';
import { deriveSyncKeys, type SyncKeys } from './sealedFormat';
import { joiningIn, syncRepository } from './syncRepository';

// ---------------------------------------------------------------- Why a sync stops

export type StopReason =
  // The account is not what this device joined
  | 'lowerGeneration' // the server was put back to before a move. Comes before every other reason
  | 'needsKey' // another device changed the key
  | 'needsUpgrade' // the server has only notes from before sealed sync
  | 'serverEmpty'
  // The server doesn't let this device in, or doesn't sync
  | 'oldServer'
  | 'revoked'
  | 'disabled'
  | 'switchedOff'
  | 'updateRequired'
  | 'moving' // another device has moved the account, or is doing so. Try again
  // It can't take or give something just now. The rest of the sync goes on if it can, see `isPassing`
  | 'overQuota'
  | 'busy'
  | 'offline'
  | 'timedOut'
  | 'serverError'
  | 'unreadableReply'
  | 'replyTooLarge'
  // On this device
  | 'locked'
  | 'left' // it left the account or joined another, or sync was switched off here
  | 'alreadySyncing' // in this tab or another
  | 'failed'; // see the outcome's error

export class SyncStopped extends AppError {
  readonly reason: StopReason;
  readonly retryAfterSeconds?: number;

  constructor(reason: StopReason, retryAfterSeconds?: number) {
    super(`Sealed sync stopped: ${reason}`);
    this.name = 'SyncStopped';
    this.reason = reason;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

// A reason that is added to the client fails to type-check until it is here
const REASONS: Record<SealedSyncReason, StopReason> = {
  vault_changed: 'moving',
  key_changed: 'moving',
  move_in_progress: 'moving',
  move_lost: 'moving',
  copy_changed: 'moving',
  copy_incomplete: 'moving',
  update_required: 'updateRequired',
  storage_quota_exceeded: 'overQuota',
  sealed_sync_off: 'switchedOff',
  old_server: 'oldServer',
  revoked: 'revoked',
  disabled: 'disabled',
  // Where no item can be to blame, the server makes no sense
  too_large: 'unreadableReply',
  bad_request: 'unreadableReply',
  unexpected: 'unreadableReply',
  unreadable_reply: 'unreadableReply',
  reply_too_large: 'replyTooLarge',
  busy: 'busy',
  timed_out: 'timedOut',
  server_error: 'serverError',
  offline: 'offline',
  cannot_ask: 'failed',
  locked: 'locked',
};

/** Why an error ends a sync. Undefined for one that isn't known, which is a fault of this client */
export function stopFor(error: unknown): SyncStopped | undefined {
  if (error instanceof SyncStopped) return error;
  if (error instanceof ApplicationLockedError) return new SyncStopped('locked');
  if (error instanceof SealedSyncError) return new SyncStopped(REASONS[error.reason], error.retryAfterSeconds);
  // Whatever fails once the key is gone fails for that
  return keyManager.isLocked() ? new SyncStopped('locked') : undefined;
}

const PASSING = new Set<StopReason>(['overQuota', 'busy', 'offline', 'timedOut', 'serverError', 'unreadableReply', 'replyTooLarge']);

/** Whether it says nothing about the account or this device, so that only the step that it happened in need end */
export const isPassing = ({ reason }: SyncStopped): boolean => PASSING.has(reason);

/** Go on without something, and name why in the outcome. Of several, a full account is what the person can do something about */
export function goOnWithout(run: Pick<SealedRun, 'outcome'>, { reason, retryAfterSeconds }: SyncStopped): void {
  if (run.outcome.stopped && reason !== 'overQuota') return;
  Object.assign(run.outcome, { stopped: reason, retryAfterSeconds });
}

// ---------------------------------------------------------------- What came of it

export interface SealedOutcome {
  /** Why it wasn't all done. Absent if it was */
  stopped?: StopReason;
  /** Everything that the server had was pulled, whatever became of the rest */
  hasPulled?: true;
  /** What the server asked for, if it did */
  retryAfterSeconds?: number;
  /** For `failed` */
  error?: unknown;
  /** Items that the server took, and that were stored here */
  pushed: number;
  pulled: number;
  /** Notes that are stored differently now, or not any more */
  changedNoteIds: string[];
  /** By the names that they are kept under here */
  arrivedFiles: string[];
  /** Notes that this sync put into a conflict, or whose conflict has another server's side now */
  conflictNoteIds: string[];
  /** Notes put into the bin instead of deleted, as many went at once */
  heldDeletions: number;
  /** Notes that the server had taken as they were here, and then had no trace of. This device's side is in their history, or the note in the bin */
  lostByServer: string[];
  /** Everything that is known not to be in step, from earlier syncs too */
  unverified: UnverifiedItem[];
  /** How many more couldn't be verified than there is room to list */
  unverifiedMore: number;
  heldBack: HeldBackItem[];
  /** Entries of a page that were no items, and so have no name to be recorded under */
  nameless: number;
  /** Notes with files that neither this device nor the server has. Unknown if the sync ended before it looked for them */
  lackingFiles?: { noteId: string; attachmentIds: string[] }[];
  /** Unknown if no page was pulled */
  inboxCount?: number;
}

/** An item by the token that it had. What it holds is read again when it is needed, as it can be large and change */
export interface ItemName {
  kind: SealedKind;
  id: string;
  token: string;
}

export interface SealedRun {
  server: SealedServer;
  vault: VaultRef;
  keys: SyncKeys;
  /** Tells this joining from another, see `joiningIn` */
  joining: string;
  outcome: SealedOutcome;
  /** Live notes deleted so far, and how many that may reach */
  deletions: { used: number; limit: number | null };
  /** By `kind id`: items and files not to be tried again in this sync, as it could only end the same way */
  givenUp: Set<string>;
  /** Whether something is to go up in another round */
  hasMoreToPush: boolean;
  /** Files of notes that were deleted by another device, to be removed at the end if nothing else names them */
  freed: Set<string>;
  /** Files that a note named before this sync stored another state of it. Removed like those, but only if the server has them */
  dropped: Set<string>;
  /** Whether the last pull has got to its end, so that what isn't here isn't still to come */
  hasAll: boolean;
  /** Files the server says it lacks, though items that it has name them */
  missing: Set<string>;
  /** Files sent in this sync. A server that lacks one of them all the same gets it from the next */
  sentFiles: Set<string>;
  /** Files whose upload had no end, or one that says nothing about them. That counts once a later request gets through */
  lostUploads: { id: string; reason: string }[];
  /** No more files are sent, or fetched, in this sync */
  hasEnded: { sending: boolean; fetching: boolean };
  /** What was taken by an answer that had no room for all the files that are missing. Sent again, it says the rest */
  askAgain: ItemName[];
  /** Clean notes, each with its token, and the versions of them that the server skipped: it may not have the note */
  skipped: Map<string, { token: string; versions: string[] }>;
  /** Those that it was asked for */
  askedFor: Set<string>;
  /** Items the server called bad, by themselves. They are only to blame if it takes something else */
  accused: HeldBackItem[];
  /** Whether it has taken anything in this sync */
  makesSense: boolean;
}

/** Start with the joining that is stored now. Asks the server nothing */
export async function startRun(server: SealedServer): Promise<SealedRun> {
  const opened = await syncRepository.openDevice();
  if (!opened) throw new SyncStopped('left');
  const { device, syncKey } = opened;
  return {
    server,
    vault: { generation: device.generation, keyId: device.keyId },
    keys: await deriveSyncKeys(syncKey),
    joining: device.wrappedSyncKey,
    outcome: emptyOutcome(),
    deletions: { used: 0, limit: null },
    givenUp: new Set(),
    hasMoreToPush: false,
    freed: new Set(),
    dropped: new Set(),
    hasAll: false,
    missing: new Set(),
    sentFiles: new Set(),
    lostUploads: [],
    hasEnded: { sending: false, fetching: false },
    askAgain: [],
    skipped: new Map(),
    askedFor: new Set(),
    accused: [],
    makesSense: false,
  };
}

export const emptyOutcome = (): SealedOutcome => ({
  pushed: 0, pulled: 0, changedNoteIds: [], arrivedFiles: [], conflictNoteIds: [], heldDeletions: 0, lostByServer: [],
  unverified: [], unverifiedMore: 0, heldBack: [], nameless: 0,
});

/**
 * Ask for the vault, and go on only if it is the one that this device has joined. A server that
 * is behind this device comes first: whatever else it says is from before what is known here.
 */
export async function checkVault({ server, vault }: Pick<SealedRun, 'server' | 'vault'>): Promise<void> {
  const now = await getVault(server);
  if (now.generation < vault.generation) throw new SyncStopped('lowerGeneration');
  if (now.state === 'legacy') throw new SyncStopped('needsUpgrade');
  if (now.state === 'empty') throw new SyncStopped('serverEmpty');
  if (now.generation !== vault.generation || now.keyId !== vault.keyId) throw new SyncStopped('needsKey');
}

// ---------------------------------------------------------------- Storing

type RunStore = 'notes' | 'note_versions' | 'sync_metadata' | 'sealed_sync' | 'deletions' | 'saved_searches' | 'attachments' | 'thumbnails';
export type RunTransaction = Pick<IDBPTransaction<JotteryDB, RunStore[], 'readwrite'>, 'objectStore'>;

/** What a transaction for reading has, and one for writing too */
export interface ReadTransaction {
  objectStore<Name extends RunStore>(name: Name): Pick<IDBPObjectStore<JotteryDB, RunStore[], Name, 'readonly'>, 'get' | 'getKey' | 'getAll' | 'getAllKeys'> & {
    index<Index extends IndexNames<JotteryDB, Name>>(index: Index): Pick<IDBPIndex<JotteryDB, RunStore[], Name, Index, 'readonly'>, 'getAll' | 'getAllKeys'>;
  };
}

/** Always in this order and all of them, but for the files, so that no write can forget one */
const RUN_STORES: RunStore[] = [
  STORES.NOTES, STORES.NOTE_VERSIONS, STORES.SYNC_METADATA, STORES.SEALED_SYNC, STORES.DELETIONS, STORES.SAVED_SEARCHES,
];

/**
 * The one way in which a sync stores anything: in one transaction, which first makes sure that
 * this device is still in the account that the sync is of.
 */
export function storeIn<Result>(
  run: Pick<SealedRun, 'joining'>,
  write: (tx: RunTransaction) => Promise<Result>,
  { withFiles = false }: { withFiles?: boolean } = {}
): Promise<Result> {
  return writeTogether(withFiles ? [...RUN_STORES, STORES.ATTACHMENTS, STORES.THUMBNAILS] : RUN_STORES, async tx => {
    await requireJoining(run, tx);
    return write(tx);
  });
}

async function requireJoining({ joining }: Pick<SealedRun, 'joining'>, tx: ReadTransaction): Promise<void> {
  const metadata = await tx.objectStore(STORES.SYNC_METADATA).get('metadata') as SyncMetadata | undefined;
  if (await joiningIn(tx) !== joining || !metadata?.syncEnabled) throw new SyncStopped('left');
}

/** Read the same way. The person's own saves wait only for what is being written, so nothing else may be done in `storeIn` */
export function readIn<Result>(run: Pick<SealedRun, 'joining'>, read: (tx: ReadTransaction) => Promise<Result>): Promise<Result> {
  return readTogether([...RUN_STORES, STORES.ATTACHMENTS], async tx => {
    await requireJoining(run, tx);
    return read(tx);
  });
}

/** Store or remove records of the sync itself */
export async function putRecords(tx: RunTransaction, records: Record<string, SealedSyncRecord | undefined>): Promise<void> {
  const store = tx.objectStore(STORES.SEALED_SYNC);
  for (const [key, record] of Object.entries(records)) {
    if (record) await store.put(record, key);
    else await store.delete(key);
  }
}
