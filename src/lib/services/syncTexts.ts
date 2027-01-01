/**
 * What the person is told for each reason that the sync of an account, joining it or moving it can
 * give. Every one is here, so that none is shown as a name from the code; the texts are in
 * src/locales. Several that mean the same to a person share one.
 */

import type { HeldBackItem, MoveTrouble, PasswordCase, UnverifiedItem } from '../types';
import type { MoveStop } from './sealedMove';

/** A reason, whoever gave it. `updateApp` is the move's name for it */
export type AnyStop = MoveStop | 'updateApp';

/** By the name of its text */
export const STOP_TEXTS: Record<AnyStop, string> = {
  lowerGeneration: 'restored',
  committed: 'needsKey',
  needsKey: 'needsKey',
  needsUpgrade: 'needsUpgrade',
  serverEmpty: 'emptied',
  newAccount: 'noKeyYet',
  oldServer: 'oldServer',
  revoked: 'revoked',
  disabled: 'disabled',
  switchedOff: 'switchedOff',
  updateRequired: 'updateApp',
  updateApp: 'updateApp',
  moving: 'moving',
  overQuota: 'overQuota',
  busy: 'busy',
  offline: 'offline',
  timedOut: 'timedOut',
  serverError: 'serverError',
  unreadableReply: 'unreadableReply',
  replyTooLarge: 'replyTooLarge',
  locked: 'locked',
  cancelled: 'cancelled',
  left: 'left',
  alreadySyncing: 'alreadySyncing',
  failed: 'failed',
  unknownUser: 'unknownUser',
  unreadableKey: 'unreadableKey',
  alreadyMoved: 'alreadyMoved',
  noKey: 'noKey',
  foreignKey: 'foreignKey',
  noGenerationLeft: 'noGenerationLeft',
  keepsChanging: 'keepsChanging',
  copyIncomplete: 'copyIncomplete',
  tooMuchLeft: 'tooMuchLeft',
  notCommitted: 'notCommitted',
};

export interface StopText { title: string; body: string }

/** The keys of what to say. That the notes are safe here goes with each, as `accountSync.safe` */
export const stopText = (reason: AnyStop): StopText => {
  const text = `accountSync.stop.${STOP_TEXTS[reason]}`;
  return { title: `${text}.title`, body: `${text}.body` };
};

export const PASSWORD_TEXTS: Record<PasswordCase, StopText> = {
  changedElsewhere: { title: 'accountSync.password.differsTitle', body: 'accountSync.password.differs' },
  cannotOpen: { title: 'accountSync.password.cannotOpenTitle', body: 'accountSync.password.cannotOpen' },
  damaged: { title: 'accountSync.password.damagedTitle', body: 'accountSync.password.damaged' },
};

export const TROUBLE_TEXTS: Record<MoveTrouble, string> = {
  unreadable: 'accountSync.left.reason.unreadable',
  badId: 'accountSync.left.reason.badId',
  badDate: 'accountSync.left.reason.badDate',
  tooLarge: 'accountSync.left.reason.tooLarge',
  refused: 'accountSync.left.reason.refused',
};

/** Besides these, `reason` can be the name of a field that can't be written down */
export const HELD_TEXTS: Record<string, string> = {
  too_large: 'accountSync.health.held.tooLarge',
  bad_request: 'accountSync.health.held.refused',
  unreadable: 'accountSync.health.held.unreadable',
};
export const heldText = ({ reason }: Pick<HeldBackItem, 'reason'>): string =>
  Object.hasOwn(HELD_TEXTS, reason) ? HELD_TEXTS[reason] : 'accountSync.health.held.value';

/** The rest are all ways of not opening as what it says it is */
export const UNVERIFIED_TEXTS: Record<string, string> = {
  noHead: 'accountSync.health.unverified.missing',
  contradiction: 'accountSync.health.unverified.contradiction',
};
export const unverifiedText = ({ reason }: Pick<UnverifiedItem, 'reason'>): string =>
  Object.hasOwn(UNVERIFIED_TEXTS, reason) ? UNVERIFIED_TEXTS[reason] : 'accountSync.health.unverified.unreadable';

/** The name of a device, which the server could have changed: one line, and nothing that turns the text around it */
export const shownName = (name: string): string =>
  // eslint-disable-next-line no-control-regex
  name.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/g, '').trim().slice(0, 80);
