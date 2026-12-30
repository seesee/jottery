/**
 * The sync of a device that has joined a sealed account (docs/sync-protocol.md, version 2).
 * syncService.ts calls it in place of version 1's, which such a device never runs.
 *
 * A sync is up to three rounds of push, pull and files. It can end anywhere, by an error or by
 * the app being closed, and the next goes on from what is stored.
 */

import { SyncStopped, checkVault, emptyOutcome, startRun, stopFor, type SealedOutcome, type SealedRun } from './sealedRun';
import { SealedSyncError, type SealedServer } from './sealedClient';
import { fetchFiles, sendMissing } from './sealedFiles';
import { pull } from './sealedPull';
import { push } from './sealedPush';
import { readRecords } from './sealedRecords';


const MAX_ROUNDS = 3;
const LOCK_NAME = 'jottery-sealed-sync';

let isRunning = false;

/**
 * Run something that no other sync of this vault may run beside, in this tab or another, for as
 * long as it takes. The browser lets go of the lock if the tab closes or crashes.
 */
export async function alone<Result>(run: () => Promise<Result>): Promise<Result | 'taken'> {
  if (isRunning) return 'taken';
  isRunning = true;
  try {
    // Every browser that the app supports has it, but not outside a secure context
    if (typeof navigator === 'undefined' || !navigator.locks) return await run();
    return await navigator.locks.request(LOCK_NAME, { ifAvailable: true }, async lock => lock ? run() : 'taken' as const);
  } finally {
    isRunning = false;
  }
}

export type OnPage = (applied: number, remaining: number) => void;

/** Sync, and say what came of it. This never throws */
export async function syncSealed(server: SealedServer, onPage?: OnPage): Promise<SealedOutcome> {
  const outcome = await alone(() => runToEnd(server, run => rounds(run, onPage)));
  return outcome === 'taken' ? { ...emptyOutcome(), stopped: 'alreadySyncing' } : outcome;
}

/** Do something as a sync does it, and tell whatever ends it early as a reason */
export async function runToEnd(server: SealedServer, steps: (run: SealedRun) => Promise<void>): Promise<SealedOutcome> {
  let run: SealedRun | undefined;
  let outcome = emptyOutcome();
  try {
    run = await startRun(server);
    outcome = run.outcome;
    await steps(run);
  } catch (error) {
    const stop = await reasonFor(error, run);
    outcome.stopped = stop?.reason ?? 'failed';
    outcome.retryAfterSeconds = stop?.retryAfterSeconds;
    if (!stop || stop.reason === 'failed') outcome.error = error;
  }
  // What is known not to be in step is told however the sync ended, but not of another account
  if (run && outcome.stopped !== 'left') await readRecords(run).catch(() => {});
  return outcome;
}

/** A server that says its vault is another now is asked which, as that may be nothing that passes */
async function reasonFor(error: unknown, run: SealedRun | undefined): Promise<SyncStopped | undefined> {
  if (run && error instanceof SealedSyncError && (error.reason === 'vault_changed' || error.reason === 'key_changed')) {
    try {
      await checkVault(run);
    } catch (later) {
      return stopFor(later);
    }
  }
  return stopFor(error);
}

async function rounds(run: SealedRun, onPage?: OnPage): Promise<void> {
  await checkVault(run);
  for (let round = 1; round <= MAX_ROUNDS; round++) {
    run.hasMoreToPush = false;
    let isFull = false;
    /** An account that is full can still be pulled */
    const unlessFull = async (send: () => Promise<void>) => {
      try {
        if (!isFull) await send();
      } catch (error) {
        const stop = stopFor(error);
        if (stop?.reason !== 'overQuota') throw error;
        isFull = true;
        run.outcome.retryAfterSeconds = stop.retryAfterSeconds;
      }
    };

    await unlessFull(() => push(run));
    await pull(run, onPage);
    await fetchFiles(run);
    await unlessFull(() => sendMissing(run));
    if (isFull) run.outcome.stopped = 'overQuota';
    if (isFull || !run.hasMoreToPush) return;
  }
}

