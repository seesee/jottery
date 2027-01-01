/**
 * Who may sync this vault at a time, in this tab and in others. The syncs of a sealed account and
 * joining one run alone. Version 1's run beside each other, as they always could in two tabs, but
 * none beside those: what an old server answers mustn't be stored once an account is joined.
 *
 * Nobody queues for a turn. One waiting to be alone would hold up every sync that comes after it,
 * for as long as another tab's hangs. So whoever can't go now is told, and may ask again.
 */

import { getCurrentNotebook } from '../utils/notebookPath';

/** Notebooks of one site are vaults of their own, and one's sync is nothing to another */
const lockName = () => `jottery-sealed-sync:${getCurrentNotebook().dbName}`;
/** Keeps nobody from anything: it only tells the other windows, for which a move looks like any sync otherwise */
const moveName = () => `jottery-sealed-move:${getCurrentNotebook().dbName}`;

let isAlone = false;
/** Calls of version 1 under way in this tab, those included that were given up as stuck */
let beside = 0;

let movingHere = 0;

/** Run a move, or give one up, and let the other windows see it */
export async function whileMoving<Result>(run: () => Promise<Result>): Promise<Result> {
  movingHere++;
  try {
    if (typeof navigator === 'undefined' || !navigator.locks) return await run();
    return await navigator.locks.request(moveName(), { mode: 'shared', ifAvailable: true }, run);
  } finally {
    movingHere--;
  }
}

/** Whether another window moves the account of this vault, or gives that up */
export async function isMovedElsewhere(): Promise<boolean> {
  if (movingHere > 0 || typeof navigator === 'undefined' || !navigator.locks) return false;
  const { held = [] } = await navigator.locks.query();
  return held.some(({ name }) => name === moveName());
}

/** The browser lets go of the lock if the tab closes or crashes */
async function inTurn<Result>(mode: LockMode, run: () => Promise<Result>): Promise<Result | 'taken'> {
  // Every browser that the app supports has it, but not outside a secure context
  if (typeof navigator === 'undefined' || !navigator.locks) return await run();
  return await navigator.locks.request(lockName(), { mode, ifAvailable: true }, async lock => lock ? run() : 'taken' as const);
}

/**
 * Run something that no other sync of this vault may run beside, for as long as it takes. A
 * device joins a sealed account only within this.
 */
export async function alone<Result>(run: () => Promise<Result>): Promise<Result | 'taken'> {
  return inTurn('exclusive', async () => {
    if (isAlone || beside > 0) return 'taken';
    isAlone = true;
    try {
      return await run();
    } finally {
      isAlone = false;
    }
  });
}

/**
 * Run something that stores what version 1 of the protocol answers, for as long as it really
 * takes. Only here is it certain whether this device has joined an account.
 */
export async function besideOthers<Result>(run: () => Promise<Result>): Promise<Result | 'taken'> {
  return inTurn('shared', async () => {
    if (isAlone) return 'taken';
    beside++;
    try {
      return await run();
    } finally {
      beside--;
    }
  });
}
