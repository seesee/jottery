/**
 * What the screens say about the account that this device syncs, and what their buttons start.
 * The components only draw it: the cards at the top of the app and in the sync settings, and the
 * dialogue that is open.
 */

import { derived, get, writable, type Readable } from 'svelte/store';
import { isLocked, syncsEnded, syncStopped } from '../stores/appStore';
import { dismissMove, moveView, type MoveView } from './accountMove';
import type { LeftItem, MovePurpose } from './sealedMove';
import { stopFor, type StopReason } from './sealedRun';
import {
  accountNeed, isLookDue, isPasswordOwed, joinAccount, joinView, keepPaused, lookAtAccount, passwordCase, showPassword, upgradeLater, useOwnPassword,
  type AccountNeed, type JoinView, type OwnPasswordAnswer, type UploadAnswer,
} from './syncAccount';
import { PASSWORD_TEXTS, stopText, type AnyStop } from './syncTexts';
import { outOfStep } from './vaultHealthService';
import type { PasswordCase } from '../types';
import { toast } from '../utils/toast.svelte';
import { translate } from '../utils/translate';

// ---------------------------------------------------------------- Dialogues

/** `move` shows what runs, or how it ended. `carryOn` asks for the password of one that was stopped */
export type AccountDialog = 'upgrade' | 'replaceKey' | 'carryOn' | 'move' | 'password' | 'samePassword' | 'upload';
export const accountDialog = writable<AccountDialog | null>(null);

/** What only the app can open */
export const openElsewhere = writable<'settings' | 'health' | null>(null);
/** Vault Health is far down its tab, and comes into view if somebody was sent there */
export const isHealthAskedFor = writable(false);

/** For when the app locks */
export function forgetScreens(): void {
  accountDialog.set(null);
  openElsewhere.set(null);
  isHealthAskedFor.set(false);
  dismissedStop.set(null);
  lookedInto.set(null);
}

// ---------------------------------------------------------------- Cards

export interface Words { key: string; values?: Record<string, string | number> }
export type Deed = AccountDialog | 'later' | 'keepPaused' | 'settings' | 'health' | 'dismissMove' | 'dismissJoin' | 'dismissStop';

export interface Card {
  id: 'move' | 'join' | 'need' | 'stopped' | 'passwordCase' | 'owed' | 'outOfStep';
  tone: 'info' | 'warning' | 'good';
  title: Words;
  /** `isQuiet`: it changes all the time, and isn't read out each time */
  body: (Words & { isQuiet?: true })[];
  /** The last one is what most people want. One that is safe to press by mistake comes first */
  deeds: { deed: Deed; label: string }[];
}

export interface AccountState {
  move: MoveView | null;
  join: JoinView | null;
  need: AccountNeed;
  stopped: { reason: StopReason; retryAfterSeconds?: number } | null;
  passwordCase?: PasswordCase;
  isPasswordOwed: boolean;
  outOfStep: number;
}

const own = (key: string, values?: Words['values']): Words => ({ key: `accountSync.${key}`, ...(values && { values }) });
const label = (deed: Deed, key: string) => ({ deed, label: `accountSync.${key}` });

/** Nothing to tell, as they are over by themselves or are the person's own doing */
const PASSING: readonly StopReason[] = ['locked', 'cancelled', 'left', 'alreadySyncing'];
/** Nothing syncs until somebody does something, so it isn't left for whoever opens the settings */
const URGENT: readonly StopReason[] = ['updateRequired', 'revoked', 'overQuota'];

export const moveTitle = (purpose: MovePurpose): string => `accountSync.move.${purpose === 'upgrade' ? 'upgradeTitle' : 'replaceTitle'}`;

function ofMove(move: MoveView): Card {
  const show = [label('move', 'move.show')];
  const also = move.passwordChanged ? [own('move.passwordChanged')] : [];
  const card = (title: Words, tone: Card['tone'] = 'info', deeds = show, ...body: Words[]): Card => ({ id: 'move', tone, title, body: [...body, ...also], deeds });
  switch (move.step) {
    case 'running': return card({ key: moveTitle(move.purpose) }, 'info', show, own('move.waits'));
    case 'givingUp': return card(own('move.giveUpTitle'));
    case 'password': return card(own('move.passwordTitle'), 'warning');
    case 'agree': return card(own('left.title'), 'warning');
    case 'elsewhere': return card(own('elsewhere.title'));
    case 'lost': return card(own('elsewhere.lostTitle'));
    case 'stopped': return card({ key: stopText(move.reason).title }, 'warning');
    case 'gaveUp': return card(own('move.gaveUp'), 'info', [label('dismissMove', 'close')]);
    case 'done': return card(own(move.purpose === 'upgrade' ? 'move.upgradeDone' : 'move.replaceDone'), 'good');
  }
}

function ofJoin(join: JoinView): Card {
  if (join.step === 'done') return { id: 'join', tone: join.tone === 'success' ? 'good' : 'info', title: join.text, body: [], deeds: [label('dismissJoin', 'close')] };
  const { progress } = join;
  return {
    id: 'join', tone: 'info', title: own('join.gettingTitle'), deeds: [label('password', 'move.show')],
    body: [...(progress ? [{ ...own('move.readOf', progress), isQuiet: true as const }] : []), own('move.keepOpen')],
  };
}

/** Why the account's password is asked for */
export const passwordWords = ({ why, isAnother }: Extract<AccountNeed, { kind: 'password' }>): { title: Words; body: Words } => ({
  title: own('join.title'),
  body: isAnother ? own('join.almost') : own(`join.${why}`),
});

/** Another device that is at it. The person can have forgotten */
export const begunWords = ({ begunBy }: { begunBy?: string | null }): Words[] =>
  begunBy === undefined ? [] : [begunBy === null ? own('upgrade.begun') : own('upgrade.begunOn', { device: begunBy })];

/** That it isn't finished is not said while it may be */
export const unfinishedWords = ({ purpose, mayBeDone }: Pick<Extract<AccountNeed, { kind: 'unfinished' }>, 'purpose' | 'mayBeDone'>): { title: Words; body: Words } => mayBeDone
  ? { title: own('move.uncertainTitle'), body: own('move.uncertain') }
  : { title: own(purpose === 'upgrade' ? 'move.unfinishedUpgrade' : 'move.unfinishedReplace'), body: own('move.unfinished') };

function ofNeed(need: AccountNeed, where: 'top' | 'settings', isRefused: boolean): Card | undefined {
  const card = (title: Words, tone: Card['tone'], deeds: Card['deeds'], ...body: Words[]): Card => ({ id: 'need', tone, title, body, deeds });
  const isTop = where === 'top';
  switch (need.kind) {
    case 'none': return undefined;
    case 'upgrade':
      if (isTop && !need.isNew && !isRefused) return undefined;
      return card(own('upgrade.title'), isRefused ? 'warning' : 'info', [
        ...(isTop && !isRefused ? [label('later', 'later')] : []), label('upgrade', 'upgrade.start'),
      ], ...(isRefused ? [own('upgrade.refused')] : []), ...begunWords(need), own('upgrade.body'));
    case 'unfinished': {
      const { title, body } = unfinishedWords(need);
      return card(title, 'info', [label('carryOn', 'carryOn')], body);
    }
    case 'password': {
      const { title, body } = passwordWords(need);
      // What kept the last try from its end, as its dialogue can have been hidden
      return card(title, 'warning', [label('password', 'join.enter')], body, ...(need.trouble ? [{ key: stopText(need.trouble).title }] : []));
    }
    case 'emptied':
      if (need.isPaused) return isTop ? undefined : card(own('emptied.title'), 'warning', [label('upload', 'emptied.upload')], own('emptied.paused'));
      return card(own('emptied.title'), 'warning', [label('keepPaused', 'emptied.keepPaused'), label('upload', 'emptied.upload')], own('emptied.body'), own('safe'));
    case 'behind':
      return card(own('stop.restored.title'), 'warning', isTop ? [label('settings', 'openSettings')] : [], own(need.canDelete ? 'stop.restored.body' : 'stop.restoredBefore'), own('safe'));
    case 'oldServer': {
      const { title, body } = stopText('oldServer');
      return isTop ? undefined : card({ key: title }, 'warning', [], { key: body }, own('safe'));
    }
  }
}

/** The sync was refused because of what the upgrade would settle */
const isRefusedFor = ({ need, stopped }: AccountState): boolean =>
  need.kind === 'upgrade' && (stopped?.reason === 'updateRequired' || stopped?.reason === 'needsUpgrade');

/** What is shown at the top of the app, which is one thing at most, or all that there is to say in the sync settings */
export function cardsOf(state: AccountState, where: 'top' | 'settings'): Card[] {
  const { move, join, need, stopped, passwordCase: found, outOfStep: count } = state;
  const cards: (Card | undefined)[] = [];
  const isRefused = isRefusedFor(state);
  if (move) cards.push(ofMove(move));
  else if (join) cards.push(ofJoin(join));
  // Each says more of the same than the need for it, or for what a move gave up on
  if (!move && join?.step !== 'joining') cards.push(ofNeed(need, where, isRefused));

  const isAsked = move !== null || join?.step === 'joining' || !(need.kind === 'none' || need.kind === 'upgrade');
  if (stopped && !isAsked && !isRefused && !PASSING.includes(stopped.reason) && (where === 'settings' || URGENT.includes(stopped.reason))) {
    const { title, body } = stopText(stopped.reason);
    cards.push({
      id: 'stopped', tone: 'warning', title: { key: title }, body: [{ key: body }, own('safe')],
      deeds: where === 'top' ? [label('dismissStop', 'close'), label('settings', 'openSettings')] : [],
    });
  }
  if (where === 'top') return cards.filter(card => card !== undefined).slice(0, 1);

  if (found && join?.step !== 'joining') {
    const { title, body } = PASSWORD_TEXTS[found];
    cards.push({ id: 'passwordCase', tone: 'warning', title: { key: title }, body: [{ key: body }, own('password.fixHint')], deeds: [label('samePassword', 'join.useOwn')] });
  }
  if (state.isPasswordOwed) cards.push({ id: 'owed', tone: 'info', title: own('password.owedTitle'), body: [own('password.owed')], deeds: [] });
  if (count > 0 && !stopped) cards.push({ id: 'outOfStep', tone: 'warning', title: own('attention.title'), body: [own('attention.count', { count })], deeds: [label('health', 'attention.show')] });
  return cards.filter(card => card !== undefined);
}

/** A reason that the account is being looked at for. It says something else once that is known, such as that another device has upgraded */
const lookedInto = writable<StopReason | null>(null);

/** A reason that the person has closed the card of. Another one is shown again */
const dismissedStop = writable<StopReason | null>(null);

const state: Readable<AccountState> = derived(
  [moveView, joinView, accountNeed, syncStopped, passwordCase, isPasswordOwed, outOfStep, lookedInto],
  ([move, join, need, stopped, found, isOwed, count, reason]) => ({ move, join, need, stopped: stopped?.reason === reason ? null : stopped, ...(found && { passwordCase: found }), isPasswordOwed: isOwed, outOfStep: count }),
);

/** Nothing over what a dialogue says already */
export const topCard: Readable<Card | undefined> = derived([state, accountDialog, dismissedStop], ([now, dialog, dismissed]) => {
  if (dialog) return undefined;
  const [card] = cardsOf(now, 'top');
  return card?.id === 'stopped' && now.stopped?.reason === dismissed ? undefined : card;
});
export const settingsCards: Readable<Card[]> = derived(state, now => cardsOf(now, 'settings'));

// ---------------------------------------------------------------- What the buttons do

/** An answer that can't be stored is told as an error, and the question stays, for the person to answer it again */
export async function act(deed: Deed): Promise<void> {
  try {
    await done(deed);
  } catch (error) {
    toast.error(translate(stopText(stopOf(error)).title));
  }
}

async function done(deed: Deed): Promise<void> {
  switch (deed) {
    case 'later': return upgradeLater();
    case 'keepPaused': return keepPaused();
    case 'settings':
    case 'health': return openElsewhere.set(deed);
    case 'dismissMove': return dismissMove();
    case 'dismissJoin': return joinView.set(null);
    case 'dismissStop': return dismissedStop.set(get(syncStopped)?.reason ?? null);
    default: accountDialog.set(deed);
  }
}

/** What an answer of a joining or an upload leaves to say: that it is over, or why it isn't */
export type Said =
  | { isOver: true; tone: 'success' | 'info'; text: Words }
  | { isOver: false; wrong: string }
  | { isOver: false; stop: AnyStop };

/** What to show for an error that nobody thought of, or for one that stops things in a known way */
export function stopOf(error: unknown): AnyStop {
  const stop = stopFor(error);
  if (!stop) console.error('[Account] Failed:', error);
  return stop?.reason ?? 'failed';
}

export function sayOf(result: UploadAnswer, asked: 'account' | 'vault' = 'account'): Said {
  switch (result.state) {
    case 'joined': return { isOver: true, tone: 'success', text: own(result.passwordDiffers ? 'join.doneDiffers' : 'join.done') };
    case 'wrongPassword': return { isOver: false, wrong: `accountSync.join.${asked === 'vault' ? 'wrongHere' : 'wrong'}` };
    case 'needsPassword': return { isOver: false, wrong: 'accountSync.join.almost' };
    case 'syncIsRunning': return { isOver: false, stop: 'alreadySyncing' };
    // The next sync goes on with it, and says by itself what is in its way
    case 'stopped': return result.isInNow ? { isOver: true, tone: 'info', text: own('join.goesOn') } : { isOver: false, stop: result.reason };
  }
}

const ofOwn = (answer: OwnPasswordAnswer): Said => answer === 'done' ? { isOver: true, tone: 'success', text: own('password.fixed') }
  : answer === 'wrongPassword' ? { isOver: false, wrong: 'accountSync.join.wrongHere' } : { isOver: false, stop: answer.stopped };

/** The one that runs, for a dialogue that is shown again while it does */
let joining: Promise<Said> | undefined;
export const joiningNow = (): Promise<Said> | undefined => get(joinView)?.step === 'joining' ? joining : undefined;

/**
 * Join with the account's password, or give the account this device's. It goes on without its
 * dialogue once the password was right, and how it ended is then on the card
 */
export function startJoin(password: string, usesOwn = false): Promise<Said> {
  return joining = (async () => {
    const said = await (usesOwn ? useOwnPassword(password).then(ofOwn) : joinAccount(password).then(result => sayOf(result)))
      .catch((error: unknown): Said => ({ isOver: false, stop: stopOf(error) }));
    const isHidden = get(joinView) !== null && get(accountDialog) !== 'password';
    // In it, but without having given it this device's password: nothing else would tell of that
    const isHalfway = usesOwn && 'stop' in said && get(accountNeed).kind === 'none' && get(passwordCase) !== undefined;
    const over = said.isOver ? said : isHalfway ? { tone: 'info' as const, text: own('join.doneDiffers') } : undefined;
    joinView.set(isHidden && over ? { step: 'done', tone: over.tone, text: over.text } : null);
    // What has no name isn't in what is needed yet
    if (isHidden && 'stop' in said && said.stop === 'failed') accountNeed.update(need => need.kind === 'password' ? { ...need, trouble: 'failed' } : need);
    return said;
  })();
}

/** Close a dialogue that is over, but not another that was opened meanwhile */
export const closeDialog = (...own: AccountDialog[]): void => accountDialog.update(open => open && own.includes(open) ? null : open);

/** From the question whether to go on, to the move that was begun or given up. If another window had ended it there is none, and nothing to show */
export const showMove = (): void => accountDialog.update(open => open === 'carryOn' || open === 'move' ? get(moveView) && 'move' : open);

/** The dialogue that goes on from where a move ended, if there is anything to go on with */
export function dialogFor(need: AccountNeed): AccountDialog | undefined {
  switch (need.kind) {
    case 'unfinished': return 'carryOn';
    case 'password': return 'password';
    case 'upgrade': return 'upgrade';
    case 'emptied': return 'upload';
    default: return undefined;
  }
}

// ---------------------------------------------------------------- What can't be converted

/** What becomes of it. `lost`: the old copy goes with the switch, as its key is the one that is replaced */
export type Fate = 'copy' | 'here' | 'oldOnly' | 'lost' | 'gone';
const FATES: Fate[] = ['lost', 'oldOnly', 'copy', 'here', 'gone'];

/** The worst first */
export function groupsOf(items: readonly LeftItem[], purpose: MovePurpose): { fate: Fate; items: LeftItem[] }[] {
  const fateOf = (item: LeftItem): Fate => item.isGone ? 'gone' : item.canCopy || item.copiedTo ? 'copy' : item.isHeldHere ? 'here' : purpose === 'upgrade' ? 'oldOnly' : 'lost';
  return FATES.map(fate => ({ fate, items: items.filter(item => fateOf(item) === fate) })).filter(group => group.items.length > 0);
}

// ---------------------------------------------------------------- Keeping up

/** What a sync found that can need an answer of the person */
const ASKS: readonly StopReason[] = ['lowerGeneration', 'committed', 'needsKey', 'needsUpgrade', 'serverEmpty', 'oldServer', 'updateRequired'];

/**
 * Look at the account when a sync stops over it, and after one that didn't if something is asked for:
 * another window or device can have settled it. @returns To be called when it is over
 */
export function followSync(): () => void {
  const failed = (error: unknown) => { console.warn('[Account] Could not look at the account:', error); };
  let last: StopReason | undefined;
  let ended = get(syncsEnded);
  const endEnded = syncsEnded.subscribe(count => {
    if (count === ended) return;
    ended = count;
    if (get(isLocked)) return;
    if (isLookDue()) lookAtAccount().catch(failed);
    else if (get(isPasswordOwed)) showPassword().catch(failed); // a sealed account's sync sends it
  });
  const endStopped = syncStopped.subscribe(stopped => {
    const { reason } = stopped ?? {};
    const isNew = reason !== last;
    last = reason;
    if (!reason || !isNew || !ASKS.includes(reason) || get(isLocked)) return;
    lookedInto.set(reason);
    lookAtAccount().catch(failed).finally(() => { lookedInto.update(other => other === reason ? null : other); });
  });
  return () => { endEnded(); endStopped(); };
}

/** How far it is, in quarters. That is often enough for somebody who has it read out */
export function quarterOf({ read = 0, of }: { read?: number; of?: number } = {}): number | undefined {
  return of ? Math.min(4, Math.floor(4 * read / of)) * 25 : undefined;
}
