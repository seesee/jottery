/**
 * The sync of a device that has joined a sealed account (docs/sync-protocol.md, version 2).
 * syncService.ts calls it in place of version 1's, which such a device never runs.
 *
 * A sync is up to three rounds of push, pull and files. It can end anywhere, by an error or by
 * the app being closed, and the next goes on from what is stored. A push that ends early
 * doesn't keep the pull from being made, unless the reason is the account or this device.
 */

import { SyncStopped, emptyOutcome, goOnWithout, isPassing, startRun, stopFor, type SealedOutcome, type SealedRun } from './sealedRun';
import { SealedSyncError, type SealedServer } from './sealedClient';
import { fetchFiles, removeFreed } from './sealedFiles';
import { compare, prepare } from './sealedOldItems';
import { askForSkipped, pull } from './sealedPull';
import { push, sendMissing } from './sealedPush';
import { gotThrough, readRecords } from './sealedRecords';
import { checkVault, sendOwedKey } from './sealedVault';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';

const MAX_ROUNDS = 3;

export type OnPage = (applied: number, remaining: number) => void;

/** Sync, and say what came of it. This never throws */
export async function syncSealed(server: SealedServer, onPage?: OnPage): Promise<SealedOutcome> {
  const outcome = await alone(() => syncInTurn(server, onPage));
  return outcome === 'taken' ? { ...emptyOutcome(), stopped: 'alreadySyncing' } : outcome;
}

/** The same for whoever has the turn already. An unfinished joining goes on first */
export const syncInTurn = (server: SealedServer, onPage?: OnPage): Promise<SealedOutcome> => runToEnd(server, run => rounds(run, onPage));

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
    // The person can do something about a full account, and that comes before what passes by itself
    if (!stop || !isPassing(stop) || outcome.stopped !== 'overQuota') {
      outcome.stopped = stop?.reason ?? 'failed';
      outcome.retryAfterSeconds = stop?.retryAfterSeconds;
    }
    if (!stop || stop.reason === 'failed') outcome.error = error;
  }
  // What is known not to be in step is told however the sync ended, but not of another account
  if (run && outcome.stopped !== 'left') {
    await removeFreed(run).catch(() => {});
    await readRecords(run).catch(() => {});
  }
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

/** @returns Whether it got to its end. What only it ended for is named in the outcome */
async function got(run: SealedRun, step: (run: SealedRun) => Promise<void>): Promise<boolean> {
  try {
    await step(run);
    return true;
  } catch (error) {
    const stop = stopFor(error);
    if (!stop || !isPassing(stop)) throw error;
    // That is an answer about what was sent, so the connection is there
    if (stop.reason === 'overQuota') await gotThrough(run);
    goOnWithout(run, stop);
    return false;
  }
}

async function rounds(run: SealedRun, onPage?: OnPage): Promise<void> {
  await checkVault(run);
  // What was typed since has to be there as it is prepared, or pulled against
  if (run.isJoining && (await syncRepository.getSealedDevice())?.joinStage === 'prepare') await prepare(run);
  // Before anything else, as until then another device has to be given the old password
  await got(run, async () => { await sendOwedKey(run); });
  if (run.isJoining) {
    // Also if it had got to its end: what another device did since then counts
    await pull(run, onPage);
    await compare(run);
  }
  for (let round = 1; round <= MAX_ROUNDS; round++) {
    run.hasMoreToPush = false;
    const isPushed = await got(run, push);
    await pull(run, onPage);
    run.outcome.hasPulled = true;
    await got(run, askForSkipped);
    await fetchFiles(run);
    if (!isPushed || !await got(run, sendMissing) || !run.hasMoreToPush) return;
  }
}
