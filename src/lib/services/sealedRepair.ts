/**
 * What a person can do about an item that is out of step in a sealed account: fetch it once
 * more, for which it takes the turn of a sync, or put this device's copy in its place.
 */

import type { Attachment, Note, NoteSyncMetadata, NoteVersion, SavedSearch, SealedKind, UnverifiedItem } from '../types';
import { flushBeforeSync } from '../utils/pendingSave';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { ownTokenOf, revise } from './recordChange';
import { getItem, type SealedServer } from './sealedClient';
import { newToken } from './sealedFormat';
import { fetchFile } from './sealedFiles';
import { isKnownKind, openSealed } from './sealedItems';
import { deletionsToHold } from './sealedNotes';
import { applyOpened } from './sealedPull';
import { reportUnverified } from './sealedRecords';
import { checkVault, putRecords, startRun, storeIn, type RunTransaction, type SealedOutcome, type SealedRun } from './sealedRun';
import { change, noteIn, putNote, putSearch, searchIn, type Change } from './sealedState';
import { alone, runToEnd } from './sealedSync';
import { heldKey, isInConflict, syncRepository, unverifiedKey } from './syncRepository';
import type { RepairResult } from './vaultHealthService';

/** The device's own credentials for its server */
async function serverOf(): Promise<SealedServer | undefined> {
  const metadata = await syncRepository.getMetadata();
  if (!metadata?.syncEnabled || !metadata.apiKey || !metadata.syncEndpoint) return undefined;
  return { endpoint: metadata.syncEndpoint, apiKey: await cryptoService.decryptText(JSON.parse(metadata.apiKey), requireMasterKey()) };
}

/** Take a step in the turn of a sync. What came of it is stored like a sync's, for the caller to show */
async function step(act: (run: SealedRun) => Promise<RepairResult>): Promise<{ result: RepairResult; outcome?: SealedOutcome }> {
  const server = await serverOf().catch(() => undefined);
  if (!server) return { result: 'failed' };
  let result: RepairResult = 'failed';
  const outcome = await alone(() => runToEnd(server, async run => {
    await checkVault(run);
    result = await act(run);
  }));
  return outcome === 'taken' || outcome.stopped ? { result: 'failed' } : { result, outcome };
}

/** Everything in the vault that names files: notes, their old versions, and the other sides of conflicts */
async function attachmentsByNote(): Promise<{ noteId: string; attachment: Attachment }[]> {
  const db = getDB();
  const notes: Note[] = await db.getAll(STORES.NOTES);
  const versions: NoteVersion[] = await db.getAll(STORES.NOTE_VERSIONS);
  const states = await db.getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[];
  const of = (noteId: string, attachments: unknown) => ((attachments ?? []) as Attachment[]).map(attachment => ({ noteId, attachment }));
  return [
    ...notes.flatMap(note => of(note.id, note.attachments)),
    ...versions.flatMap(version => of(version.noteId, version.attachments)),
    ...states.flatMap(state => of(state.noteId, state.conflictData?.serverAttachments)),
  ];
}

/** Ask for a file that this device lacks */
export async function fetchFileAgain(id: string): Promise<RepairResult> {
  const { result } = await step(async run => {
    const naming = (await attachmentsByNote()).filter(({ attachment }) => attachment.id === id);
    if (naming.length === 0) return 'failed';
    const found = await fetchFile(run, id, naming[0].attachment.data ?? id, [...new Set(naming.map(({ noteId }) => noteId))]);
    return ({ stored: 'repaired', absent: 'not-on-server', unverified: 'failed' } as const)[found];
  });
  return result;
}

/** Ask for an item once more. If it is what it says now, it is stored by the same rules as in a pull */
export async function fetchAgain(kind: SealedKind, id: string): Promise<{ result: RepairResult; outcome?: SealedOutcome }> {
  return step(async run => {
    const item = await getItem(run.server, run.vault, kind, id);
    if (!item) {
      await storeIn(run, tx => putRecords(tx, { [unverifiedKey(kind, id)]: undefined }));
      return 'not-on-server';
    }
    if (!isKnownKind(item)) return 'failed';
    const opened = await openSealed(item, run.keys);
    if (!opened.ok) {
      await reportUnverified(run, { kind, id, rev: item.rev, reason: opened.refusal.reason });
      return 'failed';
    }
    const { body } = opened;
    await flushBeforeSync();
    const isHeld = kind === 'note' && body.type === 'deletion' && (await deletionsToHold(run, [{ id, body }])).has(id);
    await applyOpened(run, item, body, isHeld);
    await storeIn(run, tx => putRecords(tx, { [unverifiedKey(kind, id)]: undefined }));
    return 'repaired';
  });
}

/** Whether this device can put its own copy in the place of one that doesn't open */
export const canReplace = ({ kind, rev }: UnverifiedItem): boolean => (kind === 'note' || kind === 'search') && rev !== undefined;

/**
 * Have the next sync put this device's copy over the server's. It goes up as a change, and
 * says that it follows the bad one, or the server would refuse it.
 * @returns False if there is nothing to replace, or no copy here, or one that waits in a conflict
 */
export async function replaceWithOwn(item: UnverifiedItem): Promise<boolean> {
  const { kind, id } = item;
  if (!canReplace(item)) return false;
  const server = await serverOf();
  if (!server) return false;
  const run = await startRun(server);
  let isDone = false;

  /** With the copy, and so that the next push of it names the bad one */
  const replacing = (put: (tx: RunTransaction) => Promise<void>): Change => ({
    write: async tx => {
      await put(tx);
      await putRecords(tx, { [heldKey(kind, id)]: undefined, [unverifiedKey(kind, id)]: { ...item, isReplaced: true } });
    },
    after: () => { isDone = true; },
  });
  const preparedFor = async (own: Note | SavedSearch, ofKind: 'note' | 'search') =>
    ({ joined: true, isChange: true, isBinning: false, token: newToken(), ownToken: await ownTokenOf(ofKind, own) });

  if (kind === 'note') {
    await change(run, noteIn(id), async ({ note, state }) => {
      if (!note || isInConflict(state)) return undefined;
      const replacement: Note = { ...note, ...revise(note, await preparedFor(note, 'note'), state), onlyBinned: false };
      return replacing(tx => putNote(tx, replacement));
    });
  } else {
    await change(run, searchIn(id), async ({ search }) => {
      if (!search) return undefined;
      const replacement: SavedSearch = { ...search, ...revise(search, await preparedFor(search, 'search')) };
      return replacing(tx => putSearch(tx, replacement));
    });
  }
  return isDone;
}
