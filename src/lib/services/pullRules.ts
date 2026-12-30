/**
 * What a client does with one pulled item. The rows are shared with the other
 * clients through docs/sync-rules-fixture.json, and are numbered as there: the
 * first that matches wins, so their order matters.
 *
 * A chain lists revisions newest first and starts with the item's own token.
 */

export type LocalItem =
  | { state: 'none' }
  | {
      state: 'live';
      token: string | null;
      chain: string[];
      unsent: boolean;
      onlyBinned: boolean;
      deletedElsewhere: boolean;
    }
  | { state: 'deleted'; token: string | null; chain: string[] }; // this device deleted it for good

export type RemoteItem =
  | { state: 'unverified' } // didn't open or validate
  | { state: 'absent' } // only after a complete pull, when joining
  | { state: 'live' | 'gone'; token: string; chain: string[] };

export type PullAction =
  | 'ignore' // nothing to do
  | 'report' // keep the local copy, tell the user
  | 'take' // store the server's copy
  | 'push' // keep the local copy and mark it unsent
  | 'conflict'
  | 'delete' // carry out the deletion, by the client's own rules
  | 'rebase' // put the unsent edit on top of the deletion, then push
  | 'resendDeletion';

// No switch here has a default, so a new state fails to type-check until it has a row
export function decidePull(local: LocalItem, remote: RemoteItem): PullAction {
  if (remote.state === 'unverified') return 'report'; // 1

  switch (local.state) {
    case 'none':
      switch (remote.state) {
        case 'absent':
        case 'gone':
          return 'ignore'; // 2
        case 'live':
          return 'take'; // 3
      }

    case 'deleted':
      switch (remote.state) {
        case 'absent':
        case 'gone':
          return 'ignore'; // 4
        case 'live':
          // Built on the deletion, so newer than it, even if the deletion's chain holds it too
          if (holds(remote.chain, local.token)) return 'take'; // 5
          if (holds(local.chain, remote.token)) return 'resendDeletion'; // 6
          return 'take'; // 7
      }

    case 'live': {
      if (remote.state === 'absent') {
        // A missing item means nothing, so it never deletes
        return local.deletedElsewhere ? 'ignore' : 'push'; // 8, 9
      }
      if (local.token === remote.token) return 'ignore'; // 10

      // Newer is tested first: chains from before tokens can each hold the other's revision
      const newer = holds(remote.chain, local.token);
      const older = holds(local.chain, remote.token);
      // An unsent edit beats a deletion; putting the note in the bin, if that is all, doesn't.
      // Taking it out again is an edit, or a note just restored would be deleted.
      const keepEdit = local.unsent && !local.onlyBinned;

      switch (remote.state) {
        case 'live':
          if (newer) return 'take'; // 11
          if (older) return 'push'; // 14
          return local.unsent ? 'conflict' : 'take'; // 17, 18
        case 'gone':
          if (newer) return keepEdit ? 'rebase' : 'delete'; // 12, 13
          if (older) return 'push'; // 14
          return keepEdit ? 'rebase' : 'delete'; // 15, 16
      }
    }
  }
}

/** A missing token is never in a chain */
function holds(chain: string[], token: string | null): boolean {
  return token !== null && chain.includes(token);
}
