/** The shared rules for a pulled item (docs/sync-rules-fixture.json) through the real store: each case is stored, applied, and looked at */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import rules from '../../../docs/sync-rules-fixture.json';
import { caseBodies, type SameNoteCase } from '../../test/sameNote';
import { closeVault, EARLIER, encrypt, ID, joinedVault, noteBody, runOf, token, type JoinedVault } from '../../test/sealedVault';
import type { DeletionRecord, Note } from '../types';
import { asServerSide, storeConflict } from './conflictService';
import { getDB, STORES } from './db';
import { keyManager } from './keyManager';
import type { LocalItem, PullAction, RemoteItem } from './pullRules';
import type { DeletionBody, NoteBody } from './sealedBody';
import { noteFrom } from './sealedItems';
import { applyNote } from './sealedNotes';
import { isInConflict, syncRepository } from './syncRepository';

interface Case { name: string; local: LocalItem; remote: RemoteItem; action: PullAction }
type Stored = Case & { remote: { state: 'live' | 'gone'; token: string; chain: string[] }; isBinned?: boolean };

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(closeVault);

const note = (): Promise<Note | undefined> => getDB().get(STORES.NOTES, ID(1));
const deletion = (): Promise<DeletionRecord | undefined> => getDB().get(STORES.DELETIONS, ID(1));
const stateOf = () => syncRepository.getNoteSyncMetadata(ID(1));
const waits = async () => isInConflict(await stateOf());

async function hold(local: LocalItem): Promise<void> {
  if (local.state === 'deleted') {
    const record: DeletionRecord = { id: ID(1), kind: 'note', deletedAt: EARLIER, synced: true, token: token(local.token), chain: local.chain.map(token) };
    await getDB().put(STORES.DELETIONS, record);
  }
  if (local.state !== 'live') return;
  const { token: own, chain, unsent, onlyBinned, deletedElsewhere } = local;
  const deleted = onlyBinned || deletedElsewhere;
  await getDB().put(STORES.NOTES, {
    id: ID(1), createdAt: EARLIER, modifiedAt: EARLIER, content: await encrypt('mine'), tags: [], attachments: [], pinned: false, archived: false,
    locked: false, deleted, ...(deleted && { deletedAt: EARLIER }), version: 1, contentHash: own ? token(own) : undefined, hashChain: chain.map(token),
    syncedAt: EARLIER, needsSync: unsent, serverHash: unsent && chain[1] ? token(chain[1]) : undefined, onlyBinned,
    ...(deletedElsewhere && { deletionHeld: true }),
  } as Note);
}

/** Each a sentence of the fixture's description, as it shows in the store */
const outcomes: Partial<Record<PullAction, (given: Stored, before: Note | undefined) => Promise<void>>> = {
  async ignore(_given, before) {
    expect(await note()).toEqual(before);
  },
  async take({ remote, isBinned = false }) {
    expect(await note()).toMatchObject({ contentHash: token(remote.token), needsSync: false, deleted: isBinned });
    expect(await waits()).toBe(false);
    expect(await deletion()).toBeUndefined();
  },
  async push({ local }) {
    expect(await note()).toMatchObject({ needsSync: true, ...(local.state === 'live' && local.token && { contentHash: token(local.token) }) });
    expect(await waits()).toBe(false);
  },
  async conflict({ remote }) {
    expect(await waits()).toBe(true);
    expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.conflictData?.serverContentHash).toBe(token(remote.token));
  },
  // Carried out by this client's own rules: a note that the other side never saw as it is here stays in the bin
  async delete({ local, remote }) {
    const wasSeen = local.state === 'live' && (local.unsent || (!!local.token && remote.chain.includes(local.token)));
    const isKept = local.state === 'live' && (local.deletedElsewhere || !wasSeen);
    if (isKept) expect(await note()).toMatchObject({ deleted: true, deletionHeld: true, needsSync: false, contentHash: token(remote.token) });
    else expect([await note(), await deletion()]).toMatchObject([undefined, { synced: true, token: token(remote.token) }]);
  },
  async rebase({ remote }) {
    expect(await note()).toMatchObject({ needsSync: true, parentHash: token(remote.token) });
  },
  async resendDeletion({ local }) {
    expect(await note()).toBeUndefined();
    expect(await deletion()).toMatchObject({ synced: false, token: local.state === 'deleted' && token(local.token) });
  },
};

describe('a pulled note goes by the shared rules in the store too', () => {
  const storable = (cases: unknown) => (cases as Case[]).filter((each): each is Stored => each.remote.state === 'live' || each.remote.state === 'gone');
  const cases = storable(rules.cases);
  const whileJoining = storable(rules.casesWhileJoining);
  it('of which most can be stored', () => expect(cases).toHaveLength(71));

  it.each([...cases.map(given => [given.name, given, false] as const), ...whileJoining.map(given => [given.name, given, true] as const)])('%s', async (_name, given, isJoining) => {
    await hold(given.local);
    const before = await note();
    const { hashChain, ...theirs } = noteBody({ hashChain: given.remote.chain.map(token) });
    const body = given.remote.state === 'live'
      ? { ...theirs, hashChain }
      : { type: 'deletion', deletedAt: EARLIER, extra: {}, contentHash: hashChain[0], hashChain } as unknown as DeletionBody;
    await applyNote({ ...await runOf(vault), isJoining }, ID(1), body);
    await outcomes[given.action]!(given, before);
  });

  it.each((rules.casesOfSameNote as unknown as SameNoteCase[]).map(given => [given.name, given] as const))('%s', async (_name, given) => {
    const { own, theirs } = await caseBodies(given);
    await hold(given.local);
    const held = (await note())!;
    await getDB().put(STORES.NOTES, { ...held, ...await noteFrom({ ...own, id: ID(1) }), needsSync: true, serverHash: held.serverHash, deletionHeld: held.deletionHeld });
    const run = await runOf(vault);
    await applyNote(run, ID(1), { ...theirs, id: ID(1) });
    await outcomes[given.action]!({ ...given, isBinned: theirs.deleted }, held);
    expect(run.outcome.conflictNoteIds).toEqual(given.action === 'conflict' ? [ID(1)] : []);
    // The dates are the server's then
    if (given.action === 'take') expect(await note()).toMatchObject({ createdAt: theirs.createdAt, modifiedAt: theirs.modifiedAt });
  });

  /** What the conflict's other side is: the server's note, or else one of its own */
  const otherSideOf = async (theirs: NoteBody, otherSide: string) =>
    asServerSide(await noteFrom({ ...theirs, id: ID(1), contentHash: token(otherSide), hashChain: [token(otherSide), token('t1')] }), keyManager.getMasterKey()!.key, true);

  it.each(rules.casesOfOpenConflict.map(given => [given.name, given] as const))('an open conflict: %s', async (_name, given) => {
    const { own, theirs } = await caseBodies(given as unknown as SameNoteCase);
    await hold(given.local as LocalItem);
    await getDB().put(STORES.NOTES, { ...await note(), ...await noteFrom({ ...own, id: ID(1) }), needsSync: true });
    await storeConflict(ID(1), await otherSideOf(theirs, given.otherSide));
    const before = [await note(), await stateOf()];

    await applyNote(await runOf(vault), ID(1), { ...theirs, id: ID(1) });

    if (given.isOver) {
      expect(await waits()).toBe(false);
      expect(await note()).toMatchObject({ contentHash: token('t2'), needsSync: false, deleted: own.deleted, pinned: own.pinned });
    } else {
      expect([await note(), await stateOf()]).toEqual(before);
    }
  });
});
