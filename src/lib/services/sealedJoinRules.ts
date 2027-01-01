/**
 * What a device decides when it joins a sealed account with notes from before: which token an old
 * item gets, what goes up after the pull, what becomes of a deletion that was still waiting, and
 * what the account is to this device in the first place. docs/sealed-join-fixture.json is the
 * contract with the other clients, and says why.
 *
 * Nothing here reads or writes storage, or draws a random token: both are for the caller.
 *
 * Nothing calls this until sealed sync is switched on
 * (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
 */

import { extendChain, repairChain, storedTokens, type ChainItem, type Revision } from './chain';
import { decidePull, type LocalItem } from './pullRules';
import { isBodyDate, isToken, legacyDate } from './sealedBody';
import type { Vault } from './sealedClient';
import { legacyToken, SealedDataError, type SyncKeys } from './sealedFormat';

// ---------------------------------------------------------------- Dates from before

// A day, perhaps with a time to the minute, the second or a part of one, and perhaps a timezone.
// White space around it and before the timezone is passed over, and decimals after the ninth, as all three clients
// do in a stored date. Which characters are white space is written out: \s is another set in each client
const SPACE = '[\\t-\\r \\u00a0\\u1680\\u2000-\\u200a\\u202f\\u205f\\u3000]*';
const OLD_DATE = new RegExp(
  `^${SPACE}(\\d{4}-\\d\\d-\\d\\d)(?:[Tt ](\\d\\d:\\d\\d)(?:(:\\d\\d)(?:\\.(\\d{1,9})\\d*)?)?` +
  `(?:${SPACE}(?:[Zz]|([+-]\\d\\d):?(\\d\\d)))?)?${SPACE}$`
);

/**
 * A date of version 1, in the one way that all clients write it in a body: in UTC, to the
 * nanosecond, with no decimals, three, six or nine. Without a timezone it is in UTC. Undefined
 * for one that not every client would read as the same time.
 */
export function readOldDate(stored: string | null | undefined): string | undefined {
  const [, day, time = '00:00', seconds = ':00', fraction = '', hours, minutes] = OLD_DATE.exec(stored ?? '') ?? [];
  const second = `${day}T${time}${seconds}${hours ? `${hours}:${minutes}` : 'Z'}`;
  if (!day || !isBodyDate(second)) return undefined;
  // Date keeps no more than milliseconds, so the decimals stay out of it
  const decimals = fraction.padEnd(9, '0').replace(/(?:000){1,3}$/, '');
  return `${new Date(second).toISOString().slice(0, 19)}${decimals && `.${decimals}`}Z`;
}

/** Whether one date from readOldDate is later than another, to the nanosecond */
function isLater(date: string, than: string): boolean {
  const sortable = (read: string) => read.slice(0, 19) + read.slice(20, -1).padEnd(9, '0');
  return sortable(date) > sortable(than);
}

// ---------------------------------------------------------------- Before the pull

export interface OldItem {
  /** For a deletion, that of what was deleted */
  kind: 'note' | 'version' | 'search';
  /** Of a version, its key */
  id: string;
  /** As it is stored: when a note or a search was modified, a version made, or something deleted */
  date: string;
  contentHash?: string | null;
}

/** One that could be sent. Version 1 let any text through */
const realToken = (value: string | null | undefined): string | null => (value && isToken(value) ? value : null);

/**
 * The token for an item from before that has no hash, or null: it keeps its own. Every device makes
 * the same, and so does the one that moves the account. Null as well if no token can be made.
 */
export async function tokenBeforeJoining({ kind, id, date, contentHash }: OldItem, keys: SyncKeys): Promise<string | null> {
  if (realToken(contentHash)) return null;
  try {
    return await legacyToken(keys, kind, id, legacyDate(date));
  } catch (error) {
    if (error instanceof SealedDataError) return null; // a line feed in the id or the date
    throw error;
  }
}

export interface UnsentItem extends OldItem, ChainItem {
  unsent: boolean;
}

/**
 * What an item gets before the first pull, or null: nothing. An unsent one gets the new token, as
 * a change from before may not have moved its hash, and the pull would then take the server's copy.
 */
export async function prepareToJoin(item: UnsentItem, newToken: string, keys: SyncKeys): Promise<Revision | null> {
  if (!item.unsent) return null;
  return extendChain({
    contentHash: realToken(item.contentHash) ?? await tokenBeforeJoining(item, keys),
    parentHash: realToken(item.parentHash),
    hashChain: storedTokens(item.hashChain).filter(isToken),
    acceptedToken: realToken(item.acceptedToken),
  }, newToken);
}

// ---------------------------------------------------------------- After the pull

export interface PulledOver {
  unsent: boolean;
  /** Putting it in the bin is its only unsent change */
  onlyBinned: boolean;
  /** This device carried out another's deletion, and still holds it in the bin */
  deletedElsewhere: boolean;
  /** The pull had something under its kind and id: the item, its deletion, or one that couldn't be verified */
  brought: boolean;
}

/** Whether a note or a search goes up, once the pull from the beginning has got to its end */
export function afterFullPull({ brought, unsent, onlyBinned, deletedElsewhere }: PulledOver): 'upload' | 'leave' {
  if (brought) return 'leave'; // decided as it came
  // Its token and chain say nothing about an item that the server doesn't have
  const local: LocalItem = { state: 'live', token: null, chain: [], unsent, onlyBinned, deletedElsewhere };
  return decidePull(local, { state: 'absent' }) === 'push' ? 'upload' : 'leave';
}

export interface OldDeletion {
  kind: 'note' | 'search';
  id: string;
  /** As it is stored */
  deletedAt: string;
}

export type ServerItem =
  /** Its chain starts with its own token */
  | { state: 'live'; modifiedAt: string; chain: readonly string[] }
  | { state: 'gone' }
  | { state: 'unverified' }
  /** Only after a complete pull */
  | { state: 'absent' };

/**
 * What becomes of a deletion that waited to be sent when this device joined, and so has no token.
 * To send it, it gets the chain, which starts with its token. Dropped, it is forgotten, and the
 * server's item is as any other that is new here.
 */
export async function settleOldDeletion(
  { kind, id, deletedAt }: OldDeletion,
  server: ServerItem,
  keys: SyncKeys
): Promise<{ outcome: 'send'; chain: string[] } | { outcome: 'drop' }> {
  const deleted = readOldDate(deletedAt);
  const own = await tokenBeforeJoining({ kind, id, date: deletedAt }, keys);
  // When in doubt the item stays: a deletion can be made again
  if (!deleted || !own || server.state === 'gone' || server.state === 'unverified') return { outcome: 'drop' };
  if (server.state === 'absent') return { outcome: 'send', chain: [own] };

  const modified = readOldDate(server.modifiedAt);
  if (!modified || isLater(modified, deleted)) return { outcome: 'drop' };
  return { outcome: 'send', chain: repairChain({ contentHash: own, hashChain: server.chain }) };
}

// ---------------------------------------------------------------- What the account is

export interface DeviceState {
  /** Whether this device has ever synced this account, in either way */
  hasSynced: boolean;
  /** Of the sealed copy that it has joined */
  generation: number | null;
  keyId: string | null;
  /** The highest ever seen for this account, 0 for none */
  highestGeneration: number;
  /** Of the key that a move of this device saved */
  pendingKeyId: string | null;
}

export type Situation =
  | 'oldServer' // no version 2
  | 'lowerGeneration' // put back from a backup, or made up: send nothing
  | 'committed' // this device's move went through, and it didn't hear
  | 'current'
  | 'needsKey'
  | 'needsUpgrade'
  | 'serverEmpty' // emptied since this device synced it
  | 'newAccount';

/**
 * What the account is to this device. The first that fits wins, so their order matters.
 * @param vault - Null for a server without version 2 that still accepts this device
 */
export function situation(vault: Vault | null, device: DeviceState): Situation {
  if (!vault) return 'oldServer';
  if (vault.generation < Math.max(device.highestGeneration, device.generation ?? 0)) return 'lowerGeneration';
  switch (vault.state) {
    case 'ready':
      if (vault.keyId === device.pendingKeyId) return 'committed';
      return vault.generation === device.generation && vault.keyId === device.keyId ? 'current' : 'needsKey';
    case 'legacy':
      return 'needsUpgrade';
    case 'empty':
      return device.hasSynced ? 'serverEmpty' : 'newAccount';
  }
}
