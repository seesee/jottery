/** What a sync does with the versions in a note's history. One never changes, and is known by its id */

import type { NoteVersion } from '../types';
import { asTimestampString } from '../utils/timestamps';
import { resolveVersion } from './chain';
import { STORES } from './db';
import { legacyDate, type VersionBody } from './sealedBody';
import { legacyToken, type SyncKeys } from './sealedFormat';
import { versionFrom } from './sealedItems';
import type { ReadTransaction, RunTransaction, SealedRun } from './sealedRun';
import { change } from './sealedState';
import { sentKey } from './syncRepository';

interface HeldVersion {
  version?: NoteVersion;
  isSent: boolean;
}

export const versionIn = (key: string) => async (tx: ReadTransaction): Promise<HeldVersion> => ({
  version: await tx.objectStore(STORES.NOTE_VERSIONS).get(key),
  isSent: (await tx.objectStore(STORES.SEALED_SYNC).getKey(sentKey('version', key))) !== undefined,
});

/** One that stays on this device for good: from before a client had ids for them, or kept in case the server lost what it holds */
export const isOnlyHere = ({ versionKey, noteId }: Pick<NoteVersion, 'versionKey' | 'noteId'>): boolean => versionKey.startsWith(`${noteId}:local:`);

/** A version with the token of the state it holds, which one from before there were any gets from its date */
export async function withToken(keys: SyncKeys, version: NoteVersion): Promise<NoteVersion> {
  if (version.contentHash) return version;
  return { ...version, contentHash: await legacyToken(keys, 'version', version.versionKey, legacyDate(asTimestampString(version.createdAt))) };
}

/** Another device took the same id for another state, so this one's goes on under a new one, and is to be sent */
async function renameIn(tx: RunTransaction, version: NoteVersion): Promise<void> {
  await tx.objectStore(STORES.NOTE_VERSIONS).delete(version.versionKey);
  await tx.objectStore(STORES.NOTE_VERSIONS).add({ ...version, versionKey: crypto.randomUUID() });
}

export async function applyVersion(run: SealedRun, body: VersionBody): Promise<void> {
  await change(run, versionIn(body.versionKey), async ({ version, isSent }) => {
    const own = version && await withToken(run.keys, version);
    const action = resolveVersion(own && { id: own.versionKey, contentHash: own.contentHash }, { id: body.versionKey, contentHash: body.contentHash });
    const markSent = (tx: RunTransaction) => tx.objectStore(STORES.SEALED_SYNC).put({ sent: true }, sentKey('version', body.versionKey));
    if (action === 'ignore') {
      // One from a backup can have got another number there, and would differ for good
      const renumbered = version && version.version !== body.version ? { ...version, version: body.version } : undefined;
      if (isSent && !renumbered) return undefined;
      return {
        write: async tx => {
          if (renumbered) await tx.objectStore(STORES.NOTE_VERSIONS).put(renumbered);
          await markSent(tx);
        },
      };
    }
    const pulled = await versionFrom(body);
    return {
      write: async tx => {
        if (action === 'storeAndRename' && own) await renameIn(tx, own);
        await tx.objectStore(STORES.NOTE_VERSIONS).put(pulled);
        await markSent(tx);
      },
      after: () => {
        run.outcome.pulled++;
        run.hasMoreToPush ||= action === 'storeAndRename';
      },
    };
  });
}

/**
 * The server took a version that was pushed, or has another under its id.
 * @param isAnother - Whether what it has is another state than was sent
 */
export async function versionAccepted(run: SealedRun, pushed: NoteVersion, isAnother: boolean): Promise<void> {
  await change(run, versionIn(pushed.versionKey), async ({ version, isSent }) => {
    const own = version && await withToken(run.keys, version);
    // A pull can have renamed it meanwhile
    if (!own || own.contentHash !== pushed.contentHash) return undefined;
    if (isAnother) {
      return {
        write: async tx => {
          await renameIn(tx, own);
          await tx.objectStore(STORES.SEALED_SYNC).delete(sentKey('version', own.versionKey));
        },
        after: () => { run.hasMoreToPush = true; },
      };
    }
    if (isSent) return undefined;
    return {
      write: async tx => { await tx.objectStore(STORES.SEALED_SYNC).put({ sent: true }, sentKey('version', own.versionKey)); },
    };
  });
}
