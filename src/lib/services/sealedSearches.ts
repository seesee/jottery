/** What a sync does with a saved search that a server has. As with a note, but nobody is asked: of two changes the later wins */

import type { ConflictData, SavedSearch } from '../types';
import { STORES } from './db';
import { decidePull } from './pullRules';
import { changeAnyway, revise } from './recordChange';
import { asRead, RefusedBody, type DeletionBody, type SearchBody } from './sealedBody';
import { bodyOfSearch, deletionFrom, searchFrom, UnwritableItem } from './sealedItems';
import type { SealedRun } from './sealedRun';
import { asRemote, asServers, change, hasChainOf, putSearch, removeSearch, searchAsLocal, searchIn, type Change } from './sealedState';
import { acceptedTokenOf, needsPush } from './syncRepository';

const contentsOf = ({ name, query, order, deleted, extra }: SearchBody) => JSON.stringify([name, query, order, deleted, extra]);

/** Whether a search is what a body says, as every client reads it */
async function isSame(run: SealedRun, search: SavedSearch, body: SearchBody): Promise<boolean> {
  try {
    return contentsOf(asRead(await bodyOfSearch(search, run.keys))) === contentsOf(body);
  } catch (error) {
    if (error instanceof UnwritableItem || error instanceof RefusedBody) return false;
    throw error;
  }
}

export async function applySearch(run: SealedRun, id: string, body: SearchBody | DeletionBody, { isAnswer = false } = {}): Promise<void> {
  const remote = asRemote(body);
  const pushAgain = () => { run.hasMoreToPush = true; };

  await change(run, searchIn(id), async (held): Promise<Change | undefined> => {
    const local = await searchAsLocal(run.keys, held);
    const { search, deletion } = held;
    const action = decidePull(local, remote);
    // One from before there were tokens can differ under the same one, and so can its chain.
    // And one that was lacked there has arrived since, with the answer lost
    if (search && local.state === 'live' && local.token === remote.token
      && (action !== 'take' || body.type !== 'search' || (!search.lackedToken && hasChainOf(search, local, remote) && await isSame(run, search, body)))) return undefined;

    const take = async (): Promise<Change | undefined> => {
      if (body.type !== 'search') return undefined;
      const taken: SavedSearch = { ...await searchFrom(body), ...asServers(remote.token, remote.chain) };
      return {
        write: async tx => {
          await putSearch(tx, taken);
          if (deletion) await tx.objectStore(STORES.DELETIONS).delete(id);
        },
        after: () => { run.outcome.pulled++; },
      };
    };
    /** This device's own goes on, on top of the server's side */
    const rebase = (): Change | undefined => {
      if (!search || local.state !== 'live') return undefined;
      const theirs = { serverContentHash: remote.token, serverHashChain: remote.chain } as ConflictData;
      const rebased: SavedSearch = { ...search, ...revise(search, changeAnyway(local.token), undefined, theirs) };
      return { write: tx => putSearch(tx, rebased), after: pushAgain };
    };

    switch (action) {
      case 'report':
        return undefined; // Only for what didn't open
      case 'ignore':
        // The server has a deletion already, and it does as well as this one
        return local.state === 'deleted' && isAnswer && body.type === 'deletion'
          ? { write: async tx => { await tx.objectStore(STORES.DELETIONS).put(deletionFrom({ kind: 'search', id }, body)); } }
          : undefined;
      case 'take':
        return take();
      case 'push': {
        if (!search || local.state !== 'live') return undefined;
        const isKnown = needsPush(search) && acceptedTokenOf(search) === remote.token;
        if (isKnown) return isAnswer ? { write: async () => {}, after: pushAgain } : undefined;
        const updated: SavedSearch = {
          ...search, contentHash: local.token ?? undefined, needsSync: true, serverHash: remote.token, lackedToken: local.unsent ? undefined : local.token ?? undefined,
        };
        return { write: tx => putSearch(tx, updated), after: pushAgain };
      }
      case 'conflict':
        // A date that can't be read is later than none
        return search && body.type === 'search' && Date.parse(search.modifiedAt) > Date.parse(body.modifiedAt) ? rebase() : take();
      case 'rebase':
        return rebase();
      case 'delete':
        if (body.type !== 'deletion') return undefined;
        return {
          write: async tx => {
            await removeSearch(tx, id);
            await tx.objectStore(STORES.DELETIONS).put(deletionFrom({ kind: 'search', id }, body));
          },
          after: () => { run.outcome.pulled++; },
        };
      case 'resendDeletion': {
        if (!deletion || local.state !== 'deleted') return undefined;
        const isKnown = !deletion.synced && deletion.acceptedToken === remote.token;
        if (isKnown && !isAnswer) return undefined;
        const { token, chain } = local;
        return {
          write: async tx => { await tx.objectStore(STORES.DELETIONS).put({ ...deletion, kind: 'search', token, chain, synced: false, acceptedToken: remote.token }); },
          after: pushAgain,
        };
      }
    }
  });
}
