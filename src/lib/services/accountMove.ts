/**
 * Upgrading the account, and replacing its encryption key, as the person sees them: what runs,
 * what it asks for, and how it ended. It runs here and not in a dialogue, so that one can be
 * hidden and shown again while the writing goes on.
 *
 * The password stays in memory for as long as the move may ask for its next step, and goes with
 * the end of it, or as the app locks.
 */

import { derived, get, writable } from 'svelte/store';
import { reloadVault } from '../stores/storeHelpers';
import { changePassword, verifyUnlockPassword } from './initService';
import { keyManager } from './keyManager';
import type { JoinResult } from './sealedJoin';
import { countLeft, giveUpMove, runMove, type LeftItem, type MoveOutcome, type MoveProgress, type MovePurpose } from './sealedMove';
import { discardMove } from './sealedMoveRecord';
import { stopFor } from './sealedRun';
import { accountNeed, inTurnSoon, lookAtAccount, rememberJoined, rememberMoveStopped, showPassword, syncAfterwards, unfinished, type AccountNeed } from './syncAccount';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { shownName, type AnyStop } from './syncTexts';
import { accountSeen } from './unlockFollowUp';
import type { MoveRecord } from '../types';

/** `passwordChanged`: on the way to a new key that didn't come, and nobody may go back to the old password in good faith */
export type MoveView = { purpose: MovePurpose; passwordChanged?: true } & (
  | { step: 'running'; progress?: MoveProgress; /** The server can't be had: when it is asked again, or nothing while it is */ waiting?: { seconds?: number }; isStopping?: true }
  /** `vault`: the one that unlocks this device, as it is now. `account`: the other one that the account has */
  | { step: 'password'; whose: 'vault' | 'account'; wasWrong: boolean }
  /** `fresh`: what wasn't in the list that was shown before. Null the first time */
  | { step: 'agree'; items: LeftItem[]; fresh: ReadonlySet<string> | null }
  | { step: 'elsewhere'; device: string | null; lastActivity?: string; canTakeOver: boolean }
  | { step: 'lost'; device: string | null }
  /**
   * `isDone`: the account has it all the same, and only this device isn't in yet. `mayBeDone`: nobody knows that.
   * `isKept`: nothing was switched, and it can be gone on with. None of them: nothing is known to say
   */
  | { step: 'stopped'; reason: AnyStop; isDone?: true; mayBeDone?: true; isKept?: true; wasGivingUp?: true; copyBytes?: number }
  | { step: 'givingUp'; waiting?: { seconds?: number }; isStopping?: true }
  | { step: 'gaveUp' }
  | { step: 'done'; leftBehind: number; mayHoldOldCopies?: true; passwordDiffers?: true }
);

export const moveView = writable<MoveView | null>(null);
export const isMoving = derived(moveView, view => view?.step === 'running' || view?.step === 'givingUp');

/** The server lets another device take over after this long */
const IDLE_MS = 15 * 60_000;

/** What the steps of one move share. A later one's answers mustn't be shown for it, nor the other way round */
interface Move {
  purpose: MovePurpose;
  password: string;
  stop: AbortController;
  /** The list as it was last shown */
  shown: LeftItem[] | null;
  agreed: Map<string, LeftItem>;
  leftBehind: number;
  /** The account has switched, and only this device is still to follow */
  isDone?: true;
  /** The password is one that was typed for the account's other one */
  isForAccount?: boolean;
  /** The vault's password was changed for it */
  hasNewPassword?: boolean;
}
let current: Move | null = null;

const entryOf = ({ name, entry }: Pick<LeftItem, 'name' | 'entry'>) => JSON.stringify([name, entry]);
const show = (move: Move, view: MoveView) => { if (current === move) moveView.set(view); };
const forget = (move: Move) => {
  move.password = '';
  if (current === move) current = null;
};

/** For when the app locks. What is stored goes on once it is unlocked */
export function forgetMove(): void {
  current?.stop.abort();
  if (current) forget(current);
  moveView.set(null);
}

// ---------------------------------------------------------------- Starting

/**
 * Begin, or go on with what is stored.
 * @param password - The vault's own. Another, if the account has one, is asked for
 * @returns False, and nothing was begun, if it isn't the vault's
 */
export async function startMove(purpose: MovePurpose, password: string, { takeOver }: { takeOver?: boolean } = {}): Promise<boolean> {
  if (!await verifyUnlockPassword(password)) return false;
  begin(purpose, password, { takeOver });
  return true;
}

/**
 * Replace the key, and change the password of this vault and of the account with it. That first,
 * as today's change of the password: closed at any moment after it, the app goes on with the
 * password that is then typed to unlock.
 * @throws As `changePassword`, if the password hasn't changed
 */
export async function replaceKeyWithNewPassword(password: string, newPassword: string): Promise<void> {
  let isChanged = false;
  try {
    await changePassword(password, newPassword, () => { isChanged = true; });
    await showPassword();
  } catch (error) {
    if (!isChanged) throw error;
    // The dialogue would say that it failed, and not that the old password is gone. The move says both, if it fails too
    console.error('[AccountMove] The password has changed, but not all that follows from it:', error);
  }
  begin('replaceKey', newPassword, { hasNewPassword: true });
}

/** Go on with what this device had begun. Another window can have ended it meanwhile, and then nothing is begun afresh */
export async function carryOnMove(password: string): Promise<boolean> {
  const record = await syncRepository.getMove();
  if (record && record.purpose !== 'firstKey') return startMove(record.purpose, password);
  await lookAtAccount();
  return true;
}

function begin(purpose: MovePurpose, password: string, { takeOver, hasNewPassword }: { takeOver?: boolean; hasNewPassword?: boolean } = {}): void {
  current?.stop.abort();
  const move: Move = { purpose, password, stop: new AbortController(), shown: null, agreed: new Map(), leftBehind: 0, hasNewPassword };
  current = move;
  go(move, { takeOver });
}

let running: Promise<void> = Promise.resolve();
/** Nobody waits for what runs, so what fails once it has ended is only noted */
const unheard = (error: unknown): void => { console.error('[AccountMove] Could not say how it ended:', error); };
/** Once nothing of a move runs any more, what follows its end included */
export const whenIdle = (): Promise<void> => running;

function go(move: Move, step?: Step): void {
  running = run(move, step).catch(unheard);
}

/** What a person has to answer first. Version 1's upkeep of the account's key would only be in the way */
const NOT_OF_VERSION_1: AccountNeed['kind'][] = ['password', 'emptied', 'behind', 'oldServer'];

/** See to the account with the password that has just unlocked the vault, and go on with a move that was under way */
export async function followUp(password: string): Promise<boolean> {
  const before = await syncRepository.getMove();
  const leftBehind = before ? await countLeft() : 0;
  const need = await lookAtAccount(password);
  // The app was closed as the server switched, and this device has just followed: that is the end of it
  if (before && before.purpose !== 'firstKey' && need.kind === 'none' && !current && !await syncRepository.getMove() && await syncRepository.isJoined()) {
    moveView.set({ purpose: before.purpose, step: 'done', leftBehind });
  }
  if (need.kind === 'unfinished') await carryOnAfterUnlock(password);
  return NOT_OF_VERSION_1.includes(need.kind) || await syncRepository.isJoined();
}

/**
 * Wait until the account was looked at since the unlock. What a device of version 1 uploads before
 * that could settle what the account becomes, so its first sync waits; one that has joined needn't
 */
export async function seeToAccount(): Promise<void> {
  const seen = accountSeen() ?? lookAtAccount().catch(error => { console.warn('[Account] Could not look at the account:', error); });
  if (!await syncRepository.isJoined()) await seen;
}

/** What this device had begun goes on by itself, unless it waits for the person */
async function carryOnAfterUnlock(password: string): Promise<void> {
  const record = await syncRepository.getMove();
  if (!record || record.purpose === 'firstKey' || current) return;
  if ((await syncRepository.getMetadata())?.account?.isMoveStopped) return;
  begin(record.purpose, password);
}

// ---------------------------------------------------------------- Running

interface Step { takeOver?: boolean; copyNotes?: boolean }

async function run(move: Move, { takeOver, copyNotes }: Step = {}): Promise<void> {
  const { purpose } = move;
  move.stop = new AbortController();
  const { signal } = move.stop;
  let progress: MoveProgress | undefined;
  let waiting: { seconds?: number } | undefined;
  const tell = () => show(move, { purpose, step: 'running', ...(progress && { progress }), ...(waiting && { waiting }), ...(signal.aborted && { isStopping: true }) });
  tell();
  askBeforeClosing(true);
  let outcome: MoveOutcome;
  try {
    await rememberMoveStopped(false);
    outcome = await inTurnSoon(() => runMove({
      purpose, password: move.password, signal, agreed: [...move.agreed.values()], ...(takeOver && { takeOver }), ...(copyNotes && { copyNotes }),
      onProgress: now => { progress = now; waiting = undefined; tell(); },
      onWaiting: seconds => { waiting = { seconds }; tell(); },
    }), () => signal.aborted || keyManager.isLocked());
    // It has ended as it has, whatever becomes of showing that
    if (outcome.state !== 'syncIsRunning') await showWhatChanged(outcome).catch(error => { console.error('[AccountMove] Could not show what changed:', error); });
  } catch (error) {
    const stop = stopFor(error);
    if (!stop) console.error('[AccountMove] Failed:', error);
    outcome = { state: 'stopped', reason: stop?.reason ?? 'failed' };
  } finally {
    askBeforeClosing(false);
  }
  await settle(move, outcome);
}

/** Whatever the answer, there can be copies that no list shows, and a joining can have stored pages */
async function showWhatChanged(outcome: MoveOutcome): Promise<void> {
  if (keyManager.isLocked()) return;
  await reloadVault();
  if (outcome.state !== 'done') return;
  if ('sync' in outcome.join && outcome.join.sync) await syncService.showOutcome(outcome.join.sync);
  if (outcome.join.state === 'joined') await rememberJoined(outcome.join);
}

/** What was there before is over by then, and nothing of it is kept */
const OVER: readonly AnyStop[] = ['alreadyMoved', 'committed', 'needsKey', 'serverEmpty'];
/** Of a server that is behind nobody knows what it will have */
const UNKNOWN: readonly AnyStop[] = ['lowerGeneration', 'oldServer'];

/** What is over by itself sooner or later, so a move that it stopped goes on with the next unlock. Everything else waits for the person */
const GOES_ON: readonly AnyStop[] = ['busy', 'offline', 'timedOut', 'serverError', 'alreadySyncing', 'locked'];

/** What is stored of a move. Storage that can't be read says nothing, and is no reason to say nothing at all */
const storedMove = async () => keyManager.isLocked() ? undefined : syncRepository.getMove().catch(error => { console.error('[AccountMove] Could not read the move:', error); return undefined; });

/**
 * What can be said of a move that ended early, which is only what is known
 * @param isUncertain - As the move itself says, which also knows it where the record is gone or can't be read
 */
async function stoppedView({ purpose, isDone }: Pick<Move, 'purpose' | 'isDone'>, reason: AnyStop, isUncertain = false): Promise<Extract<MoveView, { step: 'stopped' }>> {
  const view = { purpose, step: 'stopped', reason } as const;
  if (isDone) return { ...view, isDone };
  if (OVER.includes(reason)) return view;
  const record = await storedMove();
  if (isUncertain || (record?.purpose !== 'firstKey' && record?.isCommitSent)) return { ...view, mayBeDone: true };
  return !record || record.purpose === 'firstKey' || UNKNOWN.includes(reason) ? view : { ...view, isKept: true };
}

async function settle(move: Move, outcome: MoveOutcome): Promise<void> {
  const { purpose } = move;
  const end = async (view: MoveView) => {
    await showLeft(move);
    show(move, { ...view, ...(move.hasNewPassword && view.step !== 'done' && { passwordChanged: true }) });
    forget(move);
    if (keyManager.isLocked()) return;
    await lookAtAccount();
    await syncAfterwards();
  };
  const stopped = async (reason: AnyStop, more: { copyBytes?: number } = {}) => {
    if (!GOES_ON.includes(reason) && current === move) await rememberMoveStopped(true).catch(error => { console.error('[AccountMove] Could not note the stop:', error); });
    return end({ ...await stoppedView(move, reason, outcome.mayBeDone), ...more });
  };
  const ask = (whose: 'vault' | 'account', wasWrong = false) => show(move, { purpose, step: 'password', whose, wasWrong });

  switch (outcome.state) {
    case 'done': return settleDone(outcome, end, stopped, ask, move);
    case 'needsAgreement': {
      const before = move.shown && new Set(move.shown.map(entryOf));
      const fresh = before && new Set(outcome.items.filter(item => !before.has(entryOf(item))).map(({ name }) => name));
      move.shown = outcome.items;
      return show(move, { purpose, step: 'agree', items: outcome.items, fresh });
    }
    // This vault's own opens nothing of the account's. Where the other was asked for, that is a wrong one
    case 'needsPassword': return ask('account', !!move.isForAccount && !await isNotTheVaults(move.password));
    // The first one was this vault's, which is no mistake of the person's
    case 'wrongPassword': return ask('account', await isNotTheVaults(move.password));
    case 'inProgress': return end({
      purpose, step: 'elsewhere', device: nameOf(outcome.device), lastActivity: outcome.lastActivity,
      // One that is no longer on the account doesn't finish it
      canTakeOver: outcome.device === null || (!!outcome.lastActivity && Date.now() - Date.parse(outcome.lastActivity) >= IDLE_MS),
    });
    case 'takenOver': return end({ purpose, step: 'lost', device: nameOf(outcome.device) });
    case 'updateApp':
    case 'switchedOff': return stopped(outcome.state);
    case 'overQuota': return stopped('overQuota', { copyBytes: outcome.copyBytes });
    case 'syncIsRunning': return stopped('alreadySyncing');
    case 'stopped': return stopped(outcome.reason);
  }
}

/** What is known without the server, or what was needed before would be offered until that has answered */
async function showLeft(move: Move): Promise<void> {
  const record = await storedMove();
  if (current !== move) return;
  accountNeed.set(unfinished(record) ?? { kind: 'none' });
}

const isNotTheVaults = async (password: string): Promise<boolean> => !await verifyUnlockPassword(password);
const nameOf = (device: string | null): string | null => (device && shownName(device)) || null;

/** The account has the new copy. Whatever is left is this device's */
async function settleDone(
  { join, leftBehind, mayHoldOldCopies }: Extract<MoveOutcome, { state: 'done' }>,
  end: (view: MoveView) => Promise<void>, stopped: (reason: AnyStop) => Promise<void>, ask: (whose: 'vault' | 'account', wasWrong?: boolean) => void, move: Move
): Promise<void> {
  const { purpose } = move;
  move.isDone = true;
  move.leftBehind = Math.max(move.leftBehind, leftBehind);
  const done = (joined?: Extract<JoinResult, { state: 'joined' }>) => end({
    purpose, step: 'done', leftBehind: move.leftBehind, ...(mayHoldOldCopies && { mayHoldOldCopies }), ...(joined?.passwordDiffers && { passwordDiffers: true }),
  });
  switch (join.state) {
    case 'joined': return done(join);
    case 'needsPassword': return ask('vault');
    case 'wrongPassword': return ask('account', await isNotTheVaults(move.password));
    case 'syncIsRunning': return stopped('alreadySyncing');
    // It has the key, so the next sync goes on with what is left
    case 'stopped': return join.isInNow ? done() : stopped(join.reason);
  }
}

// ---------------------------------------------------------------- What the person answers

/** Another password, which was asked for. What was agreed to so far still holds */
export async function answerPassword(password: string): Promise<boolean> {
  const view = get(moveView);
  if (!current || view?.step !== 'password') return true;
  if (view.whose === 'vault' && !await verifyUnlockPassword(password)) {
    moveView.set({ ...view, wasWrong: true });
    return false;
  }
  current.password = password;
  current.isForAccount = view.whose === 'account';
  go(current);
  return true;
}

/** Leave behind exactly what is on the screen, or first keep copies of the notes among it that can have one */
export function agreeToLeave({ copyNotes }: { copyNotes: boolean }): void {
  const view = get(moveView);
  if (!current || view?.step !== 'agree') return;
  for (const item of view.items) current.agreed.set(entryOf(item), item);
  go(current, { copyNotes });
}

/** Nothing is lost by it: what was prepared is kept */
export function stopMove(): void {
  const view = get(moveView);
  if (!current) return;
  if (view?.step === 'running' || view?.step === 'givingUp') {
    current.stop.abort();
    moveView.set({ ...view, isStopping: true });
  } else {
    // It waits for an answer, so there is nothing to stop but that
    running = settle(current, { state: 'stopped', reason: 'cancelled' }).catch(unheard);
  }
}

/** Drop what was prepared, here and on the server. `stopMove` stops that too */
export function giveUp(): Promise<void> {
  running = drop().catch(error => { console.error('[AccountMove] Could not give up:', error); });
  return running;
}

async function drop(): Promise<void> {
  const need = get(accountNeed);
  const begun = need.kind === 'unfinished' ? need : undefined;
  const stop = new AbortController();
  const move: Move = { purpose: begun?.purpose ?? 'upgrade', password: '', stop, shown: null, agreed: new Map(), leftBehind: 0 };
  let isTaken = false;
  const take = () => {
    if (current) forget(current);
    current = move;
    isTaken = true;
  };
  try {
    const record = await syncRepository.getMove();
    // Another window was first
    if (!record || record.purpose === 'firstKey') return void await lookAtAccount();
    move.purpose = record.purpose;
    take();
    const view = await dropped(move, record);
    await showLeft(move);
    show(move, view);
  } catch (error) {
    if (!isTaken && keyManager.isLocked()) return;
    if (!isTaken) take();
    const reason = stopFor(error)?.reason ?? 'failed';
    if (reason === 'failed') console.error('[AccountMove] Could not give up:', error);
    // What is needed stays as it is: to go on with it, or to give it up
    show(move, { ...await stoppedView(move, reason, begun?.mayBeDone), wasGivingUp: true });
  }
  forget(move);
  await lookAtAccount();
}

/** Drop it, and say how that ended */
async function dropped(move: Move, { moveId, wrappedPendingKey }: MoveRecord): Promise<MoveView> {
  const { purpose, stop } = move;
  let waiting: { seconds?: number } | undefined;
  const tell = () => show(move, { purpose, step: 'givingUp', ...(waiting && { waiting }), ...(stop.signal.aborted && { isStopping: true }) });
  tell();
  await rememberMoveStopped(true); // until it is over, it isn't to go on by itself
  const result = await inTurnSoon(async () => {
    if (moveId) return giveUpMove(moveId, { signal: stop.signal, onWaiting: seconds => { waiting = { seconds }; tell(); } });
    // The server hasn't named it yet, so there is nothing there
    const isOver = await alone(async () => { await discardMove(wrappedPendingKey); });
    return { state: isOver === 'taken' ? 'syncIsRunning' as const : 'gaveUp' as const };
  }, () => stop.signal.aborted || keyManager.isLocked());
  if (result.state === 'gaveUp' || result.state === 'committed') {
    // It is over, whatever becomes of noting that. The next move that begins takes the note back
    await rememberMoveStopped(false).catch(error => { console.error('[AccountMove] Could not note the end:', error); });
  }
  switch (result.state) {
    case 'gaveUp': return { purpose, step: 'gaveUp' };
    case 'committed': return stoppedView({ purpose, isDone: true }, 'committed');
    case 'stopped': return { ...await stoppedView(move, result.reason, result.mayBeDone), wasGivingUp: true };
    default: return { ...await stoppedView(move, 'alreadySyncing'), wasGivingUp: true };
  }
}

/** The end was seen */
export function dismissMove(): void {
  if (!current) moveView.set(null);
}

// ---------------------------------------------------------------- Closing the window

/** The browser's own question, once: nothing else can be shown as a window closes. Nothing is lost by leaving */
const ask = (event: BeforeUnloadEvent) => {
  event.preventDefault();
  window.removeEventListener('beforeunload', ask);
};
function askBeforeClosing(isRunning: boolean): void {
  if (typeof window === 'undefined') return;
  window.removeEventListener('beforeunload', ask);
  if (isRunning) window.addEventListener('beforeunload', ask);
}
