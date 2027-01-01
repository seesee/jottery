/**
 * What a client does with one pulled item. The rows are shared with the other
 * clients through docs/sync-rules-fixture.json, and are numbered as there: the
 * first that matches wins, so their order matters.
 *
 * A chain lists revisions newest first and starts with the item's own token.
 */

import type { NoteBody } from './sealedBody';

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
  | { state: 'deleted'; token: string; chain: string[] }; // this device deleted it for good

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
/** @param isJoining - The device's first pull of a sealed account. Only row 15 then differs */
export function decidePull(local: LocalItem, remote: RemoteItem, { isJoining = false } = {}): PullAction {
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
      // An unsent edit beats a deletion; putting the note in the bin, if that is all, doesn't.
      // Taking it out again is an edit, or a note just restored would be deleted.
      const unsentEdit = local.unsent && !local.onlyBinned;
      // What to do when the server is behind. A note held only because another device deleted
      // it isn't sent back: that device sends the deletion again, and this one may hold the note
      // because its guard against mass deletion doubted it.
      const whenBehind = local.deletedElsewhere && !unsentEdit ? 'ignore' : 'push';

      // A missing item means nothing, so it never deletes
      if (remote.state === 'absent') return whenBehind; // 8, 9

      if (local.token === remote.token) {
        // A bin, pin or flag from before tokens may differ under an equal hash
        return remote.state === 'live' && !local.unsent ? 'take' : 'ignore'; // 10, 11
      }

      // Newer is tested first: chains from before tokens can each hold the other's revision
      const newer = holds(remote.chain, local.token);
      const older = holds(local.chain, remote.token);

      switch (remote.state) {
        case 'live':
          if (newer) return 'take'; // 12
          // Version 1 settled that deletion long ago, so nobody sends it again, and this device's
          // bin would later delete the account's note. Not if the person put it there themselves
          if (older && isJoining && local.deletedElsewhere && !local.unsent) return 'take'; // 15
          if (older) return whenBehind; // 15, 16
          return local.unsent ? 'conflict' : 'take'; // 19, 20
        case 'gone':
          if (newer) return unsentEdit ? 'rebase' : 'delete'; // 13, 14
          if (older) return whenBehind; // 15, 16
          return unsentEdit ? 'rebase' : 'delete'; // 17, 18
      }
    }
  }
}

/**
 * Whether two notes differ in nothing but their dates and chains, for the one exception to row 19:
 * there is nothing to choose between then, so the server's is taken and nobody is asked. What this
 * client doesn't know in them counts too.
 */
export const isSameNote = (own: NoteBody, theirs: NoteBody): boolean => saidBy(own) === saidBy(theirs);

/** Both come from the same reading, so their fields are in one order */
function saidBy(body: NoteBody): string {
  const {
    createdAt: _created, modifiedAt: _modified, archivedAt: _archived, lockedAt: _locked, deletedAt: _deleted,
    version: _version, contentHash: _token, parentHash: _parent, hashChain: _chain, ...said
  } = body;
  return JSON.stringify(said);
}

/** A missing token is never in a chain */
function holds(chain: string[], token: string | null): boolean {
  return token !== null && chain.includes(token);
}
