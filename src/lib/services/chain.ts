/**
 * Revision chains: what a change to a note or a search does to them, and what to do with a
 * version that arrives. docs/sealed-chain-fixture.json is the contract with the other clients,
 * and says why.
 *
 * Everything here is pure. The random part, a new token, is an argument: make it with
 * `newToken()` in sealedFormat.ts.
 *
 * Nothing calls this until sealed sync is switched on
 * (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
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

/** Cut to the newest, except that the accepted token always stays: without it, the next push is a conflict */
function cut(chain: string[], accepted: string | null | undefined): string[] {
  const kept = chain.slice(0, MAX_HASH_CHAIN_LENGTH);
  if (accepted && chain.includes(accepted) && !kept.includes(accepted)) kept[MAX_HASH_CHAIN_LENGTH - 1] = accepted;
  return kept;
}

/** The item's chain as it should be: its own hash first, and what it was built on somewhere in it */
export function repairChain({ contentHash, parentHash, hashChain, acceptedToken }: ChainItem): string[] {
  const rest = (hashChain ?? []).filter(token => token !== contentHash);
  const lacking = [acceptedToken, parentHash].filter(
    (token): token is string => !!token && token !== contentHash && !rest.includes(token)
  );
  return cut([...new Set([...(contentHash ? [contentHash] : []), ...lacking]), ...rest], acceptedToken);
}

/** The item after a change, or as its deletion */
export function extendChain(item: ChainItem, newToken: string): Revision {
  return {
    contentHash: newToken,
    parentHash: item.contentHash ?? null,
    hashChain: cut([newToken, ...repairChain(item)], item.acceptedToken),
  };
}

/** The item on top of the server's chain, `remoteChain`: a settled conflict, or an edit that outlives a deletion */
export function placeOn(item: ChainItem, remoteChain: readonly string[], newToken: string): Revision {
  const { acceptedToken } = item;
  const chain = [newToken, ...remoteChain];
  // Another device may hold it, and what the user kept was made knowing it
  if (acceptedToken && !chain.includes(acceptedToken)) chain.push(acceptedToken);
  return { contentHash: newToken, parentHash: remoteChain[0] ?? null, hashChain: cut(chain, acceptedToken) };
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
  return held.contentHash === pulled.contentHash ? 'ignore' : 'storeAndRename';
}
