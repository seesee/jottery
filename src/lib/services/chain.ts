/**
 * Revision chains: what a change to a note or a search does to them, and what to do with a
 * version that arrives. docs/sealed-chain-fixture.json is the contract with the other clients,
 * and says why.
 *
 * Everything here is pure. The random part, a new token, is an argument: make it with
 * `newToken()` in sealedFormat.ts.
 *
 * Only called once this device has joined a sealed account, which takes a server that is run with
 * `SEALED_SYNC`, and as an account is moved to one.
 */

import { MAX_HASH_CHAIN_LENGTH } from './crypto';

export interface ChainItem {
  contentHash?: string | null;
  parentHash?: string | null;
  hashChain?: readonly string[] | null;
  /** The last token a server accepted, or that was taken from one */
  acceptedToken?: string | null;
}

export interface Revision {
  contentHash: string;
  parentHash: string | null;
  hashChain: string[];
}

/** A chain as it is stored, without what is no token in it. An old or damaged row can hold anything there, and one that is no list is none */
export const storedTokens = (chain: unknown): string[] =>
  Array.isArray(chain) ? chain.filter((entry): entry is string => typeof entry === 'string' && entry !== '') : [];

/** An empty token is none */
const token = (value: string | null | undefined): string | null => value || null;

/** Cut to the newest, except that the accepted token always stays: without it, the next push is a conflict */
function cut(chain: string[], accepted: string | null): string[] {
  const kept = chain.slice(0, MAX_HASH_CHAIN_LENGTH);
  if (accepted && chain.includes(accepted) && !kept.includes(accepted)) kept[MAX_HASH_CHAIN_LENGTH - 1] = accepted;
  return kept;
}

/** The item's chain as it should be: its own hash first, and what it was built on somewhere in it */
export function repairChain(item: ChainItem): string[] {
  const own = token(item.contentHash);
  const accepted = token(item.acceptedToken);
  const rest = storedTokens(item.hashChain).filter(entry => entry !== own);
  const lacking = [accepted, token(item.parentHash)].filter(entry => entry && !rest.includes(entry));
  const first = [own, ...lacking].filter(entry => entry !== null);
  return cut([...new Set(first), ...rest], accepted);
}

/** The item after a change, or as its deletion */
export function extendChain(item: ChainItem, newToken: string): Revision {
  return {
    contentHash: newToken,
    parentHash: token(item.contentHash),
    hashChain: cut([newToken, ...repairChain(item)], token(item.acceptedToken)),
  };
}

/** The item on top of the server's chain, `remoteChain`: a settled conflict, or an edit that outlives a deletion */
export function placeOn(item: ChainItem, remoteChain: readonly string[], newToken: string): Revision {
  const accepted = token(item.acceptedToken);
  const chain = [newToken, ...remoteChain];
  // Another device may hold it, and what the user kept was made knowing it
  if (accepted && !chain.includes(accepted)) chain.push(accepted);
  return { contentHash: newToken, parentHash: remoteChain[0] ?? null, hashChain: cut(chain, accepted) };
}

/**
 * This side of an open conflict, if the other side's token is its own or in its chain. That would say
 * that the server took this side, or that it was built on the other one, and nobody has chosen yet.
 * Null if it is neither, and then the side keeps what it has.
 */
export function apartFrom(side: ChainItem, other: Pick<ChainItem, 'contentHash' | 'hashChain'>, newToken: string): Revision | null {
  const theirs = token(other.contentHash);
  const own = repairChain(side);
  if (!theirs || !own.includes(theirs)) return null;
  // With one token, which of the two chains is this side's nobody knows
  const chain = (own[0] === theirs ? repairChain(other) : own).filter(entry => entry !== theirs);
  return { contentHash: newToken, parentHash: chain[0] ?? null, hashChain: cut([newToken, ...chain], null) };
}

export type VersionAction =
  | 'store'
  | 'ignore' // held already
  | 'storeAndRename'; // the held one gets a new UUID and is unsent, and the pulled one is stored

/**
 * What to do with a pulled version, given the one held under its id. One held without a hash is
 * renamed: give it its legacy token first, or the history may show the same state twice.
 */
export function resolveVersion(
  held: { id: string; contentHash?: string | null } | null | undefined,
  pulled: { id: string; contentHash: string }
): VersionAction {
  if (held?.id !== pulled.id) return 'store';
  return token(held.contentHash) === pulled.contentHash ? 'ignore' : 'storeAndRename';
}
