/**
 * What becomes of everything that a vault holds from before, as it joins a sealed account: clean,
 * unsent, binned, deleted, in a conflict or without a hash, against an account that has the same,
 * an older, a newer, another or none of it. Both sides are looked at afterwards, and the same
 * with the app closed, or somebody typing, at every point of it.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { hash, oldNote, oldVault, putRows, reopen, type OldRows } from '../../test/oldVault';
import { openInTab } from '../../test/editorTab';
import { quickPasswords } from '../../test/movingVault';
import { actAt, closeAt, points, reset, worthActingAt, type Point } from '../../test/points';
import type { TestAccount, WireItem } from '../../test/sealedAcceptance';
import {
  closeVault, DAY, EARLIER, encrypt, ID, noteBody, NOW, pushes, searchBody, sealed, sealedDeletion, serverBody, textsOnServer, token, versionBody,
  type JoinedVault,
} from '../../test/sealedVault';
import { OTHER_KEY_ID, OTHER_SYNC_KEY, PASSWORD } from '../../test/secrets';
import { wrappedFor } from '../../test/oldVault';
import type { ConflictData, DeletionRecord, Note, NoteSyncMetadata, NoteVersion, SavedSearch, SealedDevice } from '../types';
import { getConflictInfo, resolveKeepMine, resolveKeepServer } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import { isToken, legacyDate } from './sealedBody';
import { deriveSyncKeys, legacyToken } from './sealedFormat';
import { join } from './sealedJoin';
import { savedSearchRepository } from './savedSearchRepository';
import { fetchAgain } from './sealedRepair';
import { syncSealed } from './sealedSync';
import { putFirstKey } from './sealedVault';
import { isInConflict, syncRepository } from './syncRepository';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));
vi.setConfig({ testTimeout: 60_000 });

const LATER = '2026-11-20T10:00:00.000Z';
let vault: JoinedVault;
beforeEach(async () => {
  quickPasswords();
  vault = await oldVault();
});
afterEach(async () => {
  reset();
  vi.restoreAllMocks();
  await closeVault();
});

const plant = (item: Awaited<ReturnType<typeof sealed>>, account: TestAccount = vault.account) => vault.server.plant(account, item);
/** A note as the account has it, with its chain, newest first */
const there = async (n: number, hashChain: string[], over: Parameters<typeof noteBody>[0] = {}) =>
  plant(await sealed(vault.keys, noteBody({ id: ID(n), content: `theirs ${n}`, hashChain, ...over })));
const goneThere = async (n: number, chain: string[], kind: 'note' | 'search' = 'note') => plant(await sealedDeletion(vault.keys, ID(n), chain, kind));

const note = (n: number) => getDB().get(STORES.NOTES, ID(n)) as Promise<Note | undefined>;
const search = (n: number) => getDB().get(STORES.SAVED_SEARCHES, ID(n)) as Promise<SavedSearch | undefined>;
const stateOf = (n: number) => getDB().get(STORES.SYNC_METADATA, `note:${ID(n)}`) as Promise<NoteSyncMetadata | undefined>;
const deletion = (n: number) => getDB().get(STORES.DELETIONS, ID(n)) as Promise<DeletionRecord | undefined>;
const device = async () => await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice | undefined;
const opened = async (text: string) => cryptoService.decryptText(JSON.parse(text), requireMasterKey());
const textOf = async (n: number) => { const found = await note(n); return found && opened(found.content); };
const historyOf = async (n: number) => Promise.all((await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', ID(n)) as NoteVersion[]).map(({ content }) => opened(content)));
const isWaiting = async (n: number) => isInConflict(await stateOf(n));
const theirText = async (n: number) => (await serverBody(vault, 'note', ID(n)))?.content;
const brought = async () => (await getDB().getAllKeys(STORES.SEALED_SYNC)).filter(key => String(key).startsWith('brought:'));

const UNSENT = { needsSync: true, serverHash: hash('base'), contentHash: hash('mine'), hashChain: [hash('mine'), hash('base')] };

/** A conflict as version 1 left it: the push was refused, and the server's side is stored with the state */
const oldConflict = async (n: number, over: Partial<ConflictData> = {}): Promise<NoteSyncMetadata> => ({
  noteId: ID(n), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'conflict',
  conflictData: {
    noteId: ID(n), serverContent: await encrypt(`refused ${n}`), serverTags: [], serverModifiedAt: EARLIER, serverVersion: 1, serverAttachments: [],
    serverPinned: false, serverContentHash: hash('theirs'), serverHashChain: [hash('theirs'), hash('base')], detectedAt: EARLIER, ...over,
  } as ConflictData,
});
const inConflict = { needsSync: false, contentHash: hash('mine'), hashChain: [hash('mine'), hash('base')], serverHash: hash('base') };
const waitingDeletion = (n: number, deletedAt = LATER): DeletionRecord => ({ id: ID(n), deletedAt, synced: false });
const oldSearch = async (n: number, over: Partial<SavedSearch> = {}): Promise<SavedSearch> => ({
  id: ID(n), name: await encrypt(`search ${n}`), query: await encrypt('#work'), order: 1, createdAt: EARLIER, modifiedAt: EARLIER, deleted: false,
  version: 1, needsSync: false, syncedAt: EARLIER, ...over,
});

async function joined(rows: OldRows = {}): Promise<NonNullable<Extract<Awaited<ReturnType<typeof join>>, { state: 'joined' }>>['sync']> {
  await putRows(rows);
  const result = await join(PASSWORD);
  if (result.state !== 'joined') throw new Error(`not joined: ${JSON.stringify(result)}`);
  expect(result.sync.stopped).toBeUndefined();
  expect(await brought()).toEqual([]);
  expect((await device())!.joinStage).toBeUndefined();
  return result.sync;
}

describe('a note in step with the old server', () => {
  it('that the account has as it is, stays, and isn\'t sent', async () => {
    await there(1, [hash('note 1'), hash('before')], { content: 'text 1', tags: [] });
    await joined({ notes: [await oldNote(1)] });
    expect(pushes(vault)).toEqual([]);
    expect(await note(1)).toMatchObject({ contentHash: hash('note 1'), needsSync: false });
  });

  it('that has other flags or dates there under the same hash gets those', async () => {
    await there(1, [hash('note 1')], { content: 'text 1', tags: [], pinned: true });
    await there(2, [hash('note 2')], { content: 'text 2', tags: [], modifiedAt: LATER });
    await joined({ notes: [await oldNote(1), await oldNote(2)] });
    expect(await note(1)).toMatchObject({ pinned: true, needsSync: false });
    expect(await note(2)).toMatchObject({ modifiedAt: LATER, needsSync: false });
    expect([...await historyOf(1), ...await historyOf(2)]).toEqual([]);
    expect(pushes(vault)).toEqual([]);
  });

  it('that has another chain there under the same hash gets that, and so does a saved search', async () => {
    await there(1, [hash('note 1'), hash('their way')], { content: 'text 1', tags: [] });
    await plant(await sealed(vault.keys, searchBody({ id: ID(2), name: 'search 2', query: '#work', order: 1, hashChain: [hash('search 2'), hash('their way')] })));
    await joined({
      notes: [await oldNote(1, { hashChain: [hash('note 1'), hash('my way')] })],
      searches: [await oldSearch(2, { contentHash: hash('search 2'), hashChain: [hash('search 2'), hash('my way')] })],
    });
    expect(await note(1)).toMatchObject({ hashChain: [hash('note 1'), hash('their way')], needsSync: false });
    expect(await search(2)).toMatchObject({ hashChain: [hash('search 2'), hash('their way')], needsSync: false });
    expect(await historyOf(1)).toEqual([]);
    expect(pushes(vault)).toEqual([]);
  });

  it.each([
    ['another chain', { hashChain: [hash('note 1'), hash('their way')] }, {}],
    ['another date of change', { modifiedAt: LATER }, {}],
    ['another date of its beginning', { createdAt: '2025-01-01T00:00:00.000Z' }, {}],
    ['no hash here', {}, { contentHash: undefined, hashChain: undefined }],
  ])('that is open in the editor, and has %s there, is no conflict: what is typed goes on from it', async (_what, theirs, ours) => {
    const row = await oldNote(1, ours);
    const own = row.contentHash ?? await legacyToken(vault.keys, 'note', ID(1), legacyDate(EARLIER));
    await there(1, [own], { content: 'text 1', tags: [], ...theirs });
    await putRows({ notes: [row] });
    const tab = openInTab((await noteService.getNote(ID(1)))!);
    await joined();
    expect(await isWaiting(1)).toBe(false);
    expect(await note(1)).toMatchObject({ needsSync: false, ...theirs });
    await tab.save('typed');
    expect((await syncSealed(vault.account)).conflictNoteIds).toEqual([]);
    expect([await theirText(1), await isWaiting(1), pushes(vault).flat().filter(name => name.startsWith('note'))]).toEqual(['typed', false, [`note ${ID(1)}`]]);
  });

  it('that is newer there, is taken, and nobody is asked', async () => {
    await there(1, [token('newer'), hash('note 1')]);
    const { lostByServer, conflictNoteIds } = await joined({ notes: [await oldNote(1)] });
    expect(await textOf(1)).toBe('theirs 1');
    expect([...lostByServer, ...conflictNoteIds]).toEqual([]);
    expect(pushes(vault)).toEqual([]);
  });

  it('that is older there, as the server was put back before it was moved, goes up again', async () => {
    await there(1, [hash('before')]);
    await joined({ notes: [await oldNote(1, { hashChain: [hash('note 1'), hash('before')] })] });
    expect(await theirText(1)).toBe('text 1');
  });

  it('that is another there, is taken, with this one in its history, and the server isn\'t accused', async () => {
    await there(1, [token('other')]);
    const { lostByServer } = await joined({ notes: [await oldNote(1)], states: [{ noteId: ID(1), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'synced' }] });
    expect(await textOf(1)).toBe('theirs 1');
    expect(await historyOf(1)).toEqual(['text 1']);
    expect(await textsOnServer(vault, ID(1))).toEqual(['text 1']);
    expect(lostByServer).toEqual([]);
  });

  it('that the account lacks goes up, with its versions, in the bin if it was there', async () => {
    const version = { ...await oldNote(1), versionKey: `${ID(1)}:1`, noteId: ID(1), syncedAt: EARLIER, reason: 'sync' } as unknown as NoteVersion;
    await joined({ notes: [await oldNote(1), await oldNote(2, { deleted: true, deletedAt: EARLIER })], versions: [{ ...version, content: await encrypt('an old text') }] });
    expect(await theirText(1)).toBe('text 1');
    expect(await textsOnServer(vault, ID(1))).toEqual(['an old text']);
    expect(await serverBody(vault, 'note', ID(2))).toMatchObject({ deleted: true });
    expect(await note(1)).toMatchObject({ needsSync: false, contentHash: hash('note 1') });
  });

  it('that was deleted there goes, if that deletion knows it, and into the bin if it is from before', async () => {
    await goneThere(1, [token('gone'), hash('note 1')]);
    await goneThere(2, [token('gone too')]);
    const { lostByServer } = await joined({ notes: [await oldNote(1), await oldNote(2)], states: [{ noteId: ID(2), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'synced' }] });
    expect(await note(1)).toBeUndefined();
    expect(await note(2)).toMatchObject({ deleted: true, deletionHeld: true });
    expect(lostByServer).toEqual([]);
    expect(pushes(vault)).toEqual([]);
  });

  it.each([
    ['binned', async () => noteService.deleteNote(ID(1))],
    ['taken out of the bin and put there again', async () => { await noteService.restoreNote(ID(1)); await noteService.deleteNote(ID(1)); }],
    ['left, with everything pulled again', async () => {}],
  ])('that an old deletion waits for the person with, and is %s, isn\'t lost by the server', async (_how, act) => {
    const all = Array.from({ length: 50 }, (_, n) => n + 1);
    for (const n of all) await goneThere(n, [token(`gone ${n}`)]);
    const states = all.map(n => ({ noteId: ID(n), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'synced' as const }));
    expect((await joined({ notes: await Promise.all(all.map(n => oldNote(n))), states })).lostByServer).toEqual([]);
    expect(await note(1)).toMatchObject({ deleted: true, deletionHeld: true });
    await act();
    for (let again = 0; again < 2; again++) {
      await getDB().put(STORES.SEALED_SYNC, { ...await device(), cursor: '', lastFullPull: undefined } as never, 'device');
      const { stopped, lostByServer, conflictNoteIds } = await syncSealed(vault.account);
      expect([stopped, lostByServer, conflictNoteIds]).toEqual([undefined, [], []]);
      expect(await note(1)).toMatchObject({ deleted: true });
    }
  });

  it('that is only in the bin here as another device deleted it isn\'t sent, whether the account knows of that or not', async () => {
    await goneThere(1, [token('gone')]);
    const held = { deleted: true, deletedAt: EARLIER, deletionHeld: true };
    await joined({ notes: [await oldNote(1, held), await oldNote(2, held), await oldNote(3, { ...held, ...UNSENT, onlyBinned: true })] });
    expect(pushes(vault)).toEqual([]);
    for (const n of [1, 2, 3]) expect(await note(n)).toMatchObject({ deleted: true, deletionHeld: true, needsSync: false });
  });

  it.each([
    ['opened', (item: WireItem) => { item.data = `${item.data.slice(0, -8)}AAAAAAA=`; }],
    ['read', (item: WireItem) => { item.rev = 'no revision'; }],
  ])('of which the account has a copy that can\'t be %s isn\'t sent over that, wherever the app is closed', async (_, damage) => {
    for (let stop = 1, isStopped = true; isStopped; stop++) {
      if (stop > 1) { await closeVault(); reset(); vault = await oldVault(); }
      await there(1, [hash('another')]);
      damage(vault.server.held(vault.account, 'note', ID(1))!);
      await putRows({ notes: [await oldNote(1)] });
      closeAt(stop);
      await join(PASSWORD);
      isStopped = points.isClosed;
      reset();
      await reopen();
      const { stopped, unverified } = await syncRepository.isJoined() ? await syncSealed(vault.account) : await joined();
      expect([stop, stopped, unverified.map(({ id }) => id)]).toEqual([stop, undefined, [ID(1)]]);
      expect([stop, pushes(vault)]).toEqual([stop, []]);
      expect(await textOf(1)).toBe('text 1');
    }
  });

  it('without a hash is known by the token that every device makes for it', async () => {
    const own = await legacyToken(vault.keys, 'note', ID(1), legacyDate(EARLIER));
    await there(1, [token('newer'), own]);
    const third = await legacyToken(vault.keys, 'note', ID(3), legacyDate(EARLIER));
    await there(3, [token('newer'), third]);
    await joined({ notes: [await oldNote(1, { contentHash: undefined }), await oldNote(2, { contentHash: 'abc' }), await oldNote(3, { contentHash: 'abc' })] });
    for (const n of [1, 3]) {
      expect(await textOf(n)).toBe(`theirs ${n}`);
      expect(await historyOf(n)).toEqual([]);
    }
    expect((await serverBody(vault, 'note', ID(2)))!.contentHash).toBe(await legacyToken(vault.keys, 'note', ID(2), legacyDate(EARLIER)));
  });
});

describe('a note with an unsent edit', () => {
  it('goes up on top of what the account has of it', async () => {
    await there(1, [hash('base')]);
    await joined({ notes: [await oldNote(1, UNSENT)] });
    expect(await theirText(1)).toBe('text 1');
    expect((await serverBody(vault, 'note', ID(1)))!.hashChain).toEqual([expect.any(String), hash('mine'), hash('base')]);
    expect(await isWaiting(1)).toBe(false);
  });

  it('that moved no hash isn\'t taken for what the account has', async () => {
    await there(1, [hash('same')], { pinned: false });
    await joined({ notes: [await oldNote(1, { contentHash: hash('same'), serverHash: hash('same'), needsSync: true, pinned: true })] });
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ pinned: true, content: 'text 1' });
  });

  it('is in a conflict if the account has another', async () => {
    await there(1, [token('newer'), hash('base')]);
    const { conflictNoteIds } = await joined({ notes: [await oldNote(1, UNSENT)] });
    expect(conflictNoteIds).toEqual([ID(1)]);
    expect(await getConflictInfo(ID(1))).toMatchObject({ serverContent: 'theirs 1' });
    expect(await textOf(1)).toBe('text 1');
  });

  it('outlives a deletion, but not if all it was is that it went to the bin', async () => {
    const binned = { deleted: true, deletedAt: LATER, needsSync: true, contentHash: hash('base'), serverHash: hash('base') };
    for (const n of [1, 2, 3]) await goneThere(n, [token('gone'), hash('base')]);
    await joined({ notes: [await oldNote(1, UNSENT), await oldNote(2, binned), await oldNote(3, { ...binned, serverHash: hash('older') })] });
    expect(await theirText(1)).toBe('text 1');
    expect(await note(2)).toBeUndefined();
    expect(vault.server.held(vault.account, 'note', ID(2))).toMatchObject({ gone: true });
    // Edited as well, which the hash of the server's copy shows
    expect(await note(3)).toBeDefined();
  });

  it('that no server ever took goes up, and so does one without a date that a token can be made from', async () => {
    await joined({ notes: [
      await oldNote(1, { needsSync: true, syncedAt: undefined }),
      await oldNote(2, { contentHash: undefined, modifiedAt: `${EARLIER}\n`, needsSync: true }),
      await oldNote(3, { contentHash: undefined, modifiedAt: `${EARLIER}\n` }),
    ] });
    expect(await theirText(1)).toBe('text 1');
    // No client could read their date, so they wait, and hold up nothing else
    expect((await syncRepository.getHeldBack()).map(({ id }) => id)).toEqual([ID(2), ID(3)]);
  });
});

describe('a conflict from before', () => {
  const rows = async (over?: Partial<ConflictData>): Promise<OldRows> => ({ notes: [await oldNote(1, inConflict)], states: [await oldConflict(1, over)] });

  it('is a new one with what the account has', async () => {
    await there(1, [token('newer'), hash('theirs'), hash('base')]);
    await joined(await rows());
    expect(await getConflictInfo(ID(1))).toMatchObject({ serverContent: 'theirs 1' });
    expect(await textOf(1)).toBe('text 1');
    // The server's copy was built on it
    expect(await historyOf(1)).toEqual([]);
  });

  it('with a side that the account knows nothing of leaves that in the note\'s history', async () => {
    await there(1, [token('newer'), hash('base')]);
    await joined(await rows());
    expect(await getConflictInfo(ID(1))).toMatchObject({ serverContent: 'theirs 1' });
    expect(await historyOf(1)).toEqual(['refused 1']);
  });

  it('is over if the account is at what this side was built on', async () => {
    await there(1, [hash('base')]);
    await joined(await rows());
    expect(await isWaiting(1)).toBe(false);
    expect(await theirText(1)).toBe('text 1');
    expect(await historyOf(1)).toEqual(['refused 1']);
  });

  it('is over if the account lacks the note, which goes up with the other side in its history', async () => {
    await joined(await rows());
    expect(await isWaiting(1)).toBe(false);
    expect(await theirText(1)).toBe('text 1');
    expect(await textsOnServer(vault, ID(1))).toEqual(['refused 1']);
  });

  it('counts as an unsent edit, whatever its marks and hashes say', async () => {
    const same = { ...inConflict, contentHash: hash('same'), serverHash: hash('same'), hashChain: [hash('same')] };
    await there(1, [hash('same')]);
    await goneThere(2, [token('gone'), hash('same')]);
    await joined({
      notes: [await oldNote(1, { ...same, pinned: true }), await oldNote(2, { ...same, deleted: true, deletedAt: EARLIER, needsSync: true })],
      states: [await oldConflict(1), await oldConflict(2)],
    });
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'text 1', pinned: true });
    expect(await serverBody(vault, 'note', ID(2))).toMatchObject({ content: 'text 2', deleted: true });
  });

  it('with a note that was deleted there since: this side stays, and the other is kept', async () => {
    await goneThere(1, [token('gone')]);
    await joined(await rows({ serverDeletedAt: EARLIER }));
    expect(await theirText(1)).toBe('text 1');
    expect(await historyOf(1)).toEqual(['refused 1']);
  });

  it.each<[string, Partial<ConflictData>]>([
    ['text', { serverContent: 'not encrypted' }],
    ['tags', { serverTags: ['not encrypted'] }],
  ])('whose other side has %s that can\'t be read stops nothing', async (_, damage) => {
    await there(2, [token('another')]);
    await joined(await rows(damage));
    expect(await theirText(1)).toBe('text 1');
    expect(await textOf(2)).toBe('theirs 2');
  });

  it('can be settled by the person while this device joins', async () => {
    await there(1, [hash('theirs'), hash('base')]);
    await putRows(await rows());
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      vault.server.before = undefined;
      await resolveKeepMine(ID(1));
      return undefined;
    };
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    expect(await isWaiting(1)).toBe(false);
    expect(await theirText(1)).toBe('text 1');
    expect(await historyOf(1)).toEqual(['refused 1']);
  });
});

describe('a deletion that still waited', () => {
  it('goes up if the note wasn\'t changed since, and the note isn\'t shown in between', async () => {
    await there(1, [hash('note 1')], { modifiedAt: EARLIER });
    const { changedNoteIds } = await joined({ deletions: [waitingDeletion(1)] });
    expect(vault.server.held(vault.account, 'note', ID(1))).toMatchObject({ gone: true });
    expect(changedNoteIds).toEqual([]);
    expect(await note(1)).toBeUndefined();
    expect(await deletion(1)).toMatchObject({ synced: true });
  });

  it('loses to a later change, and the note is back', async () => {
    await there(1, [token('newer')], { modifiedAt: NOW });
    await joined({ deletions: [waitingDeletion(1)] });
    expect(await textOf(1)).toBe('theirs 1');
    expect(await deletion(1)).toBeUndefined();
    expect(pushes(vault)).toEqual([]);
  });

  it('goes up if the account has nothing of the note', async () => {
    await joined({ deletions: [waitingDeletion(1)] });
    expect(pushes(vault)).toEqual([[`-note ${ID(1)}`]]);
  });

  it('is forgotten if the account has one, or if what it has can\'t be verified', async () => {
    await goneThere(1, [token('gone')]);
    await there(2, [token('damaged')]);
    const damaged = vault.server.held(vault.account, 'note', ID(2))!;
    damaged.data = `${damaged.data.slice(0, -8)}AAAAAAA=`;
    await joined({ deletions: [waitingDeletion(1), waitingDeletion(2)] });
    expect([await deletion(1), await deletion(2)]).toEqual([undefined, undefined]);
    expect(pushes(vault)).toEqual([]);
  });

  it('dated more than a day after now says nothing, as the clock was wrong', async () => {
    const at = (ms: number) => new Date(Date.parse(NOW) + ms).toISOString();
    for (const n of [1, 2]) await there(n, [hash(`note ${n}`)]);
    await joined({ deletions: [waitingDeletion(1, at(DAY + 1000)), waitingDeletion(2, at(DAY - 1000)), waitingDeletion(3, at(DAY + 1000))] });
    expect(await textOf(1)).toBe('theirs 1');
    expect(vault.server.held(vault.account, 'note', ID(2))).toMatchObject({ gone: true });
    expect(pushes(vault)).toEqual([[`-note ${ID(2)}`]]);
  });

  it('doesn\'t hold for a note that is here, as that was made or brought back since', async () => {
    await joined({ notes: [await oldNote(1)], deletions: [waitingDeletion(1)] });
    expect(await theirText(1)).toBe('text 1');
    expect(await deletion(1)).toBeUndefined();
  });

  it('that the old server had taken isn\'t sent, nor is the note', async () => {
    await goneThere(1, [token('gone')]);
    await joined({ deletions: [{ ...waitingDeletion(1), synced: true }, { ...waitingDeletion(2), synced: true }] });
    expect(pushes(vault)).toEqual([]);
  });
});

describe('a saved search', () => {
  const legacy = (n: number) => legacyToken(vault.keys, 'search', ID(n), legacyDate(EARLIER));
  it('goes by the same rules, and of two changes the later wins', async () => {
    const plantSearch = async (n: number, hashChain: string[], over = {}) => plant(await sealed(vault.keys, searchBody({ id: ID(n), name: `theirs ${n}`, hashChain, ...over })));
    await plantSearch(20, [await legacy(20)], { name: 'search 20' });
    await plantSearch(21, [token('newer'), await legacy(21)]);
    await plantSearch(22, [await legacy(22)]);
    await plantSearch(23, [token('other')], { modifiedAt: LATER });
    await goneThere(25, [token('gone'), await legacy(25)], 'search');
    const changed = { needsSync: true, modifiedAt: EARLIER };
    await joined({ searches: [
      await oldSearch(20), await oldSearch(21), await oldSearch(22, changed), await oldSearch(23, changed), await oldSearch(24), await oldSearch(25),
      await oldSearch(26, { deleted: true, deletedAt: EARLIER }),
    ] });
    const name = async (n: number) => { const found = await search(n); return found && opened(found.name); };
    expect(await Promise.all([20, 21, 22, 23, 24, 25].map(name))).toEqual(['search 20', 'theirs 21', 'search 22', 'theirs 23', 'search 24', undefined]);
    expect((await serverBody<'search'>(vault, 'search', ID(22)))!.name).toBe('search 22');
    expect(pushes(vault).flat().sort()).toEqual([22, 24, 26].map(n => `search ${ID(n)}`));
    expect(await serverBody<'search'>(vault, 'search', ID(26))).toMatchObject({ deleted: true });
  });
});

describe('what goes up only because the account lacks it', () => {
  /** What another device that had the same uploaded since, and then deleted for good */
  async function deletedByAnother(searchToken: string): Promise<void> {
    await goneThere(1, [token('gone'), hash('note 1')]);
    await goneThere(5, [token('gone too'), searchToken], 'search');
  }
  const legacySearch = () => legacyToken(vault.keys, 'search', ID(5), legacyDate(EARLIER));
  const clean = async (): Promise<OldRows> => ({ notes: [await oldNote(1)], searches: [await oldSearch(5)] });
  const isGone = async () => [await note(1), await search(5), ...(['note', 'search'] as const).map((kind, at) => vault.server.held(vault.account, kind, ID([1, 5][at]))?.gone)];
  const GONE = [undefined, undefined, true, true];
  const inStep = (n: number): NoteSyncMetadata => ({ noteId: ID(n), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'synced' });

  /** Joined, but for the push, as the server isn't reached for that */
  async function marked(rows?: OldRows): Promise<void> {
    await putRows(rows ?? await clean());
    vault.server.before = async ({ path }) => { if (path === '/api/v2/sync/push') throw new TypeError('lost'); return undefined; };
    await join(PASSWORD);
    vault.server.before = undefined;
    expect((await device())!.joinStage).toBeUndefined();
  }
  const synced = async () => expect((await syncSealed(vault.account)).stopped).toBeUndefined();
  const losses = async () => (await getDB().getAllKeys(STORES.SEALED_SYNC)).filter(key => String(key).startsWith('lost:'));

  it('goes with a deletion that comes before it is sent, wherever the app was closed', async () => {
    const stages = new Set<string>();
    for (let stop = 1, isStopped = true; isStopped; stop++) {
      if (stop > 1) { await closeVault(); reset(); vault = await oldVault(); }
      await putRows(await clean());
      vault.server.after = async () => { await points.pass?.('request'); return undefined; };
      closeAt(stop);
      await join(PASSWORD);
      isStopped = points.isClosed;
      reset();
      vault.server.after = undefined;
      await reopen();
      const held = await device();
      stages.add(held ? `${held.joinStage} ${(await note(1))!.needsSync}` : 'out');
      await deletedByAnother(await legacySearch());
      if (held) await synced(); else await joined();
      expect([stop, await isGone()]).toEqual([stop, GONE]);
    }
    expect([...stages]).toEqual(['out', 'prepare false', 'pull false', 'compare false', 'compare true', 'undefined true', 'undefined false']);
  });

  it('goes with it after the account was emptied and given its first key too', async () => {
    await joined(await clean());
    const own = [(await note(1))!.contentHash!, (await search(5))!.contentHash!];
    vault.server.empty(vault.account);
    const made = await putFirstKey(PASSWORD);
    if (!made.isStored) throw new Error('not stored');
    vault.keys = await deriveSyncKeys(made.syncKey);
    await marked({});
    expect([(await note(1))!.needsSync, (await search(5))!.needsSync]).toEqual([true, true]);
    await goneThere(1, [token('gone'), own[0]]);
    await goneThere(5, [token('gone too'), own[1]], 'search');
    await synced();
    expect(await isGone()).toEqual(GONE);
  });

  it('goes into the bin with a deletion that knows nothing of it, as any other, and isn\'t told as lost', async () => {
    // The old server had it, and no sealed one yet
    await marked({ notes: [await oldNote(1)], states: [inStep(1)] });
    await goneThere(1, [token('gone')]);
    const { stopped, lostByServer } = await syncSealed(vault.account);
    expect([stopped, lostByServer]).toEqual([undefined, []]);
    expect(await note(1)).toMatchObject({ deleted: true, deletionHeld: true, needsSync: false });
    expect(vault.server.held(vault.account, 'note', ID(1))).toMatchObject({ gone: true });
  });

  it('counts as unchanged too if no token can be made from its date', async () => {
    const undated = { contentHash: undefined, modifiedAt: `${EARLIER}\n` };
    await marked({ notes: [await oldNote(1, undated), await oldNote(2, { ...undated, needsSync: true })] });
    for (const n of [1, 2]) await goneThere(n, [token(`gone ${n}`)]);
    await syncSealed(vault.account);
    expect([(await note(1))!.deleted, (await note(2))!.deleted]).toEqual([true, false]);
  });

  it('is replaced by what another device has made of it, and nobody is asked', async () => {
    await marked({ notes: [await oldNote(1), await oldNote(2)], searches: [await oldSearch(5)], states: [inStep(1), inStep(2)] });
    await there(1, [token('newer'), hash('note 1')]);
    await there(2, [token('another')]);
    plant(await sealed(vault.keys, searchBody({ id: ID(5), name: 'theirs 5', hashChain: [token('newer'), await legacySearch()] })));
    const { conflictNoteIds, lostByServer, stopped } = await syncSealed(vault.account);
    expect([conflictNoteIds, lostByServer, stopped]).toEqual([[], [], undefined]);
    expect([await textOf(1), await textOf(2), await opened((await search(5))!.name)]).toEqual(['theirs 1', 'theirs 2', 'theirs 5']);
    expect([await historyOf(1), await historyOf(2)]).toEqual([[], ['text 2']]);
  });

  it('outlives the deletion if it was edited since, as any edit does', async () => {
    await marked();
    await reopen();
    await noteService.updateNote(ID(1), { content: 'typed' });
    await savedSearchRepository.update(ID(5), { name: 'renamed' });
    await deletedByAnother(await legacySearch());
    await synced();
    expect(await theirText(1)).toBe('typed');
    expect((await serverBody<'search'>(vault, 'search', ID(5)))!.name).toBe('renamed');
    expect([await textOf(1), await opened((await search(5))!.name)]).toEqual(['typed', 'renamed']);
  });

  it.each<[string, () => Promise<unknown>]>([
    ['a pin', () => noteService.togglePin(ID(1))],
    ['its tags', () => noteService.updateNote(ID(1), { tags: ['one'] })],
    ['taking it out of the bin', () => noteService.restoreNote(ID(1))],
  ])('outlives it after %s as well', async (what, act) => {
    const isBinned = what === 'taking it out of the bin';
    await marked({ notes: [await oldNote(1, isBinned ? { deleted: true, deletedAt: EARLIER } : {})] });
    await act();
    await goneThere(1, [token('gone'), hash('note 1')]);
    await synced();
    expect(await note(1)).toMatchObject({ deleted: false, needsSync: false });
    expect(await theirText(1)).toBe('text 1');
  });

  it.each(['nothing', 'an older state'])('is told from an edit that was unsent before this device joined, which outlives the deletion, if the account has %s', async what => {
    const edited = (kind: string) => ({ needsSync: true, contentHash: hash(`${kind} 2`), serverHash: hash(`${kind} 1`), hashChain: [2, 1, 0].map(n => hash(`${kind} ${n}`)) });
    if (what !== 'nothing') {
      await there(1, [hash('note 0')]);
      plant(await sealed(vault.keys, searchBody({ id: ID(5), name: 'theirs 5', hashChain: [hash('search 0')] })));
    }
    await marked({ notes: [await oldNote(1, edited('note'))], searches: [await oldSearch(5, edited('search'))] });
    // By somebody who had seen all but the edit
    await deletedByAnother(hash('search 1'));
    await synced();
    expect([await theirText(1), (await serverBody<'search'>(vault, 'search', ID(5)))?.type]).toEqual(['text 1', 'search']);
    expect([(await note(1))?.deleted, !!await search(5)]).toEqual([false, true]);
  });

  it('as the account has an older state, goes with a deletion that knows the newer one', async () => {
    await there(1, [hash('note 0')]);
    plant(await sealed(vault.keys, searchBody({ id: ID(5), name: 'theirs 5', hashChain: [token('search 0')] })));
    await marked({
      notes: [await oldNote(1, { hashChain: [hash('note 1'), hash('note 0')] })],
      searches: [await oldSearch(5, { contentHash: token('search 1'), hashChain: [token('search 1'), token('search 0')] })],
    });
    expect([(await note(1))!.needsSync, (await search(5))!.needsSync]).toEqual([true, true]);
    await deletedByAnother(token('search 1'));
    await synced();
    expect(await isGone()).toEqual(GONE);
  });

  it('and was edited after this device left, outlives it when it joins again', async () => {
    // Under the hash that version 1 makes of it, which doesn't say whether it is in the bin
    const row = await oldNote(1, { deleted: true, deletedAt: EARLIER });
    const contentHash = await cryptoService.computeContentHash(row);
    await marked({ notes: [{ ...row, contentHash }], searches: [await oldSearch(5)] });
    await syncRepository.leave();
    await noteService.restoreNote(ID(1));
    expect((await note(1))!.contentHash).toBe(contentHash);
    await savedSearchRepository.update(ID(5), { name: 'renamed' });
    await goneThere(1, [token('gone'), contentHash]);
    await goneThere(5, [token('gone too'), await legacySearch()], 'search');
    await joined();
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'text 1', deleted: false });
    expect((await serverBody<'search'>(vault, 'search', ID(5)))!.name).toBe('renamed');
  });

  it('and wasn\'t touched since this device left, goes with it when it joins again', async () => {
    await marked();
    await syncRepository.leave();
    await deletedByAnother(await legacySearch());
    await joined();
    expect(await isGone()).toEqual(GONE);
  });

  it('put in the bin, goes with the deletion as any that is put there', async () => {
    const act = async () => { await noteService.deleteNote(ID(1)); await noteService.deleteNote(ID(2)); };
    const ends: unknown[] = [];
    for (const isMarked of [false, true]) {
      if (isMarked) { await closeVault(); vault = await oldVault(); }
      const rows = { notes: [await oldNote(1), await oldNote(2)] };
      if (isMarked) await marked(rows);
      else {
        for (const n of [1, 2]) await there(n, [hash(`note ${n}`)], { content: `text ${n}`, tags: [] });
        await joined(rows);
      }
      await act();
      await goneThere(1, [token('gone'), hash('note 1')]);
      await goneThere(2, [token('gone')]); // knows nothing of it
      await synced();
      const two = (await note(2))!;
      ends.push([await note(1), two.deleted, two.deletionHeld, two.needsSync, vault.server.held(vault.account, 'note', ID(2))?.gone]);
    }
    expect(ends[1]).toEqual(ends[0]);
    expect(ends[0]).toEqual([undefined, true, true, false, true]);
  });

  it('in the bin since before this device joined, and not told, goes with the deletion too', async () => {
    await marked({ notes: [await oldNote(1, { deleted: true, deletedAt: LATER, needsSync: true, serverHash: hash('note 1') })] });
    await goneThere(1, [token('gone'), hash('note 1')]);
    await synced();
    expect(await note(1)).toBeUndefined();
    expect(vault.server.held(vault.account, 'note', ID(1))).toMatchObject({ gone: true });
  });

  it('settled with the server\'s side, is what the server has from then on, and goes with a deletion of that', async () => {
    await marked();
    await noteService.deleteNote(ID(1));
    await there(1, [token('another')]);
    await syncSealed(vault.account);
    expect(await isWaiting(1)).toBe(true);
    await resolveKeepServer(ID(1), (await getConflictInfo(ID(1)))!.side);
    expect(await textOf(1)).toBe('theirs 1');
    await noteService.deleteNote(ID(1));
    await goneThere(1, [token('gone'), token('another')]);
    await synced();
    expect(await note(1)).toBeUndefined();
  });

  it('edited while it was being sent, outlives a deletion of what was sent', async () => {
    await marked();
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/sync/push') return undefined;
      vault.server.after = undefined;
      await noteService.updateNote(ID(1), { content: 'typed' });
      return undefined;
    };
    vault.server.before = async ({ path }) => { if (path === '/api/v2/sync/push' && !vault.server.after) throw new TypeError('lost'); return undefined; };
    await syncSealed(vault.account);
    vault.server.before = undefined;
    await goneThere(1, [token('gone'), hash('note 1')]);
    await synced();
    expect(await theirText(1)).toBe('typed');
  });

  it('has no mark of that any more once the server took it, also if only a pull says so', async () => {
    const marks = async () => [(await note(1))!, (await search(5))!].map(({ lackedToken, needsSync }) => [lackedToken, needsSync]);
    const TAKEN = [[undefined, false], [undefined, false]];
    await marked();
    expect(await marks()).toEqual([[hash('note 1'), true], [await legacySearch(), true]]);
    // The last pull isn't answered
    vault.server.before = async ({ path }) => {
      if (path === '/api/v2/sync/pull' && pushes(vault).length > 0) throw new TypeError('lost');
      return undefined;
    };
    vault.server.requests = [];
    await syncSealed(vault.account);
    expect(await marks()).toEqual(TAKEN);

    await closeVault();
    vault = await oldVault();
    await putRows(await clean());
    // No push is ever answered. They go up one request after the other, and each sync ends with the first
    vault.server.after = async ({ path }) => { if (path === '/api/v2/sync/push') throw new TypeError('lost'); return undefined; };
    await join(PASSWORD);
    for (let n = 0; n < 3; n++) await syncSealed(vault.account);
    expect(await marks()).toEqual(TAKEN);
  });

  it('nor if it is put in the bin as the server takes it', async () => {
    await marked();
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/sync/push') return undefined;
      vault.server.after = undefined;
      await noteService.deleteNote(ID(1));
      vault.server.before = async () => { throw new TypeError('lost'); };
      return undefined;
    };
    await syncSealed(vault.account);
    const binned = (await note(1))!;
    expect(binned).toMatchObject({ deleted: true, needsSync: true, onlyBinned: true, serverHash: hash('note 1') });
    expect(binned.lackedToken).toBeUndefined();
  });

  it.each([false, true])('though the server had taken it, is told as lost when a deletion wins that doesn\'t know it (binned here: %s)', async isBinned => {
    await there(1, [hash('note 1')], { content: 'text 1', tags: [] });
    await joined({ notes: [await oldNote(1)] });
    const before = vault.server.held(vault.account, 'note', ID(1))!;
    await noteService.updateNote(ID(1), { content: 'an hour of work' });
    await synced();
    plant(before); // The server was put back
    vault.server.before = async ({ path }) => { if (path === '/api/v2/sync/push') throw new TypeError('lost'); return undefined; };
    expect((await syncSealed(vault.account)).lostByServer).toEqual([]);
    vault.server.before = undefined;
    expect(await note(1)).toMatchObject({ needsSync: true, lackedToken: (await note(1))!.contentHash });
    expect(await losses()).toEqual([`lost:note:${ID(1)}`]);
    if (isBinned) await noteService.deleteNote(ID(1));
    await goneThere(1, [token('gone'), hash('note 1')]);
    expect((await syncSealed(vault.account)).lostByServer).toEqual([ID(1)]);
    expect(await note(1)).toMatchObject({ deleted: true, deletionHeld: true });
    expect(await textOf(1)).toBe('an hour of work');
    expect((await syncSealed(vault.account)).lostByServer).toEqual([]);
    expect(await losses()).toEqual([]);
  });

  it('is no loss any more once the server has it again', async () => {
    await joined({ notes: [await oldNote(1)] });
    const before = vault.server.held(vault.account, 'note', ID(1))!;
    await noteService.updateNote(ID(1), { content: 'an hour of work' });
    await synced();
    plant(before);
    vault.server.before = async ({ path }) => { if (path === '/api/v2/sync/push') throw new TypeError('lost'); return undefined; };
    await syncSealed(vault.account);
    expect(await losses()).toHaveLength(1);
    vault.server.before = undefined;
    await synced();
    expect(await theirText(1)).toBe('an hour of work');
    expect(await losses()).toEqual([]);
  });

  it('in the state of a server that was put back, goes with a deletion, and into the bin if that knew another text', async () => {
    const chain = (n: number) => ({ hashChain: [hash(`note ${n}`), hash('before')] });
    await there(1, [hash('before')]);
    await there(2, [hash('before')]);
    await marked({ notes: [await oldNote(1, chain(1)), await oldNote(2, chain(2))], states: [inStep(1), inStep(2)] });
    expect((await note(1))!.needsSync).toBe(true);
    await goneThere(1, [token('gone'), hash('note 1'), hash('before')]);
    await goneThere(2, [token('gone'), hash('before')]);
    const { stopped, lostByServer } = await syncSealed(vault.account);
    expect([stopped, lostByServer]).toEqual([undefined, []]); // It was the old server that had it
    expect(await note(1)).toBeUndefined();
    expect(await note(2)).toMatchObject({ deleted: true, deletionHeld: true });
    expect(await textOf(2)).toBe('text 2');
  });
});

describe('files and versions', () => {
  const stored = async (id: string) => { await getDB().put(STORES.ATTACHMENTS, new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(new TextEncoder().encode(`file ${id}`).buffer as ArrayBuffer, requireMasterKey()))).buffer as ArrayBuffer, id); };
  const attached = async (id: string) => ({ id, filename: await encrypt(`${id}.txt`), mimeType: 'text/plain', size: 5, data: id });

  it('that the account lacks go up, those here aren\'t fetched again, and one that is nowhere stops nothing', async () => {
    await there(1, [hash('note 1')], { content: 'text 1', tags: [], attachments: [{ id: ID(41), filename: `${ID(41)}.txt`, mimeType: 'text/plain', size: 5, extra: {} }] });
    await stored(ID(41));
    const outcome = await joined({ notes: [await oldNote(1, { attachments: [await attached(ID(41))] }), await oldNote(2, { attachments: [await attached(ID(42))] })] });
    expect([...vault.server.vaultOf(vault.account).blobs.keys()]).toEqual([ID(41)]);
    expect(vault.server.requests.filter(({ method, path }) => method === 'GET' && path.includes(ID(41)))).toEqual([]);
    expect(outcome.lackingFiles).toEqual([{ noteId: ID(2), attachmentIds: [ID(42)] }]);
    expect(await theirText(2)).toBe('text 2');
  });

  it('a version that the account has isn\'t sent again', async () => {
    await there(1, [hash('note 1')], { content: 'text 1', tags: [] });
    plant(await sealed(vault.keys, versionBody({ versionKey: `${ID(1)}:1`, contentHash: hash('older') })));
    const old = async (number: number, name: string) => ({ ...await oldNote(1), content: await encrypt('as it was'), versionKey: `${ID(1)}:${number}`, noteId: ID(1), version: number, contentHash: hash(name), syncedAt: EARLIER, reason: 'sync' }) as unknown as NoteVersion;
    await joined({ notes: [await oldNote(1)], versions: [await old(1, 'older'), await old(2, 'later')] });
    expect(pushes(vault)).toEqual([[`version ${ID(1)}:2`]]);
  });
});

describe('a damaged row', () => {
  const chains: [string, unknown][] = [['a text', 'abc'], ['an object', {}], ['a list with holes', [null, 3, hash('note 1')]]];
  const lists: [string, unknown][] = [['a hole', [null]], ['a hole beside a file', [null, { id: ID(41), filename: 'x', mimeType: 'text/plain', size: 5, data: ID(41) }]], ['a text', 'abc'], ['an object', {}]];
  const unsent = { needsSync: true, serverHash: hash('note 1') };

  /** Whatever is damaged of note 1 and search 5, the rest goes up, now and later */
  async function restGoesOn(over: Record<string, unknown>, isNewerThere: boolean): Promise<void> {
    const searchOver = 'attachments' in over ? {} : over;
    if (isNewerThere) {
      const file = { id: ID(41), filename: 'a.txt', mimeType: 'text/plain', size: 5, extra: {} };
      await there(1, [token('newer'), hash('note 1')], { attachments: [file] });
      plant(await sealed(vault.keys, searchBody({ id: ID(5), name: 'theirs 5', hashChain: [token('newer'), hash('search 5')] })));
    }
    await joined({
      notes: [{ ...await oldNote(1), ...over } as Note, await oldNote(2), await oldNote(3, { needsSync: true })],
      searches: [{ ...await oldSearch(5, { contentHash: hash('search 5') }), ...searchOver } as SavedSearch, await oldSearch(6)],
    });
    expect([await theirText(2), await theirText(3), (await serverBody<'search'>(vault, 'search', ID(6)))?.name]).toEqual(['text 2', 'text 3', 'search 6']);
    await noteService.updateNote(ID(2), { content: 'typed' });
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    expect(await theirText(2)).toBe('typed');
  }

  describe.each(chains)('whose chain is %s', (_, hashChain) => {
    it.each([['clean', {}], ['unsent', unsent]])('counts as without one: %s', async (_state, marks) => {
      await restGoesOn({ hashChain, ...marks }, false);
      expect([await theirText(1), (await serverBody<'search'>(vault, 'search', ID(5)))!.name]).toEqual(['text 1', 'search 5']);
      expect((await serverBody(vault, 'note', ID(1)))!.hashChain.every(entry => isToken(entry))).toBe(true);
    });
    it.each([['clean', {}, 'theirs 1'], ['unsent', unsent, 'text 1']])('so what the account has of it counts: %s', async (_state, marks, text) => {
      await restGoesOn({ hashChain, ...marks }, true);
      expect(await textOf(1)).toBe(text);
      expect(await isWaiting(1)).toBe(text === 'text 1');
    });
  });

  describe.each(lists)('whose list of files is %s', (_, attachments) => {
    it.each([['clean', {}], ['unsent', unsent]])('is held back, and named: %s', async (_state, marks) => {
      await restGoesOn({ attachments, ...marks }, false);
      expect(vault.server.held(vault.account, 'note', ID(1))).toBeUndefined();
      expect(await syncRepository.getHeldBack()).toEqual([expect.objectContaining({ kind: 'note', id: ID(1) })]);
      expect(await textOf(1)).toBe('text 1');
    });
    it.each([['clean', {}, 'theirs 1'], ['unsent', unsent, 'text 1']])('stops nothing that the account has of it: %s', async (_state, marks, text) => {
      await restGoesOn({ attachments, ...marks }, true);
      expect(await textOf(1)).toBe(text);
    });
    it('goes into the history if the account has another', async () => {
      await there(1, [token('another')]);
      const version = { ...await oldNote(1), versionKey: `${ID(1)}:1`, noteId: ID(1), contentHash: hash('older'), syncedAt: EARLIER, reason: 'sync' } as unknown as NoteVersion;
      await joined({ notes: [{ ...await oldNote(1), attachments } as Note, await oldNote(2)], versions: [version] });
      expect(await textOf(1)).toBe('theirs 1');
      expect(await historyOf(1)).toContain('text 1');
      expect(await theirText(2)).toBe('text 2');
    });
    it('goes with a deletion', async () => {
      await goneThere(1, [token('gone'), hash('note 1')]);
      await joined({ notes: [{ ...await oldNote(1), attachments } as Note, await oldNote(2)] });
      expect(await note(1)).toBeUndefined();
      expect(await theirText(2)).toBe('text 2');
    });
    it('of an old version, or of the other side of a conflict, stops nothing either', async () => {
      const version = { ...await oldNote(1), content: await encrypt('as it was'), versionKey: `${ID(1)}:1`, noteId: ID(1), contentHash: hash('older'), syncedAt: EARLIER, reason: 'sync', attachments } as unknown as NoteVersion;
      await there(7, [token('newer'), hash('base')]);
      await joined({
        notes: [await oldNote(1), await oldNote(2), await oldNote(4, { attachments: [{ id: ID(41), filename: await encrypt('a.txt'), mimeType: 'text/plain', size: 5, data: ID(41) }] }), await oldNote(6, inConflict), await oldNote(7, inConflict)],
        versions: [version], states: [await oldConflict(6, { serverAttachments: attachments as never }), await oldConflict(7, { serverAttachments: attachments as never })],
      });
      expect([await theirText(1), await theirText(2), await theirText(6)]).toEqual(['text 1', 'text 2', 'text 6']);
      expect(await isWaiting(7)).toBe(true);
    });
  });
});

// ---------------------------------------------------------------- Everything at once, stopped everywhere

/** A vault with one of each, and an account that has the same of it, older, newer, other and none */
async function oneOfEach(): Promise<OldRows> {
  await there(1, [hash('note 1')], { content: 'text 1', tags: [] });
  await there(2, [token('newer'), hash('note 2')]);
  await there(4, [hash('base')]);
  await there(5, [token('newer'), hash('base')]);
  await there(6, [token('newer'), hash('base')]);
  await goneThere(8, [token('gone'), hash('note 8')]);
  await there(9, [hash('note 9')]);
  await there(10, [token('newer')], { modifiedAt: NOW });
  await there(12, [token('only there')]);
  return {
    notes: [
      await oldNote(1), await oldNote(2), await oldNote(3), await oldNote(4, UNSENT), await oldNote(5, UNSENT), await oldNote(6, inConflict),
      await oldNote(7, inConflict), await oldNote(8), await oldNote(11, { contentHash: undefined }), await oldNote(13, { deleted: true, deletedAt: EARLIER, deletionHeld: true }),
    ],
    states: [await oldConflict(6), await oldConflict(7)],
    deletions: [waitingDeletion(9), waitingDeletion(10), waitingDeletion(14)],
    searches: [await oldSearch(20), await oldSearch(21, { needsSync: true })],
  };
}

/** What both sides have in the end, by what they say */
async function ending(): Promise<Record<string, unknown>> {
  const all: Record<string, unknown> = {};
  for (const { id } of await getDB().getAll(STORES.NOTES) as Note[]) {
    const n = Number(id.slice(-4));
    const { deleted, needsSync } = (await note(n))!;
    all[`here ${n}`] = [await textOf(n), [...new Set(await historyOf(n))].sort(), ...(deleted ? ['binned'] : []), ...(needsSync ? ['unsent'] : []), ...(await isWaiting(n) ? ['in a conflict'] : [])];
  }
  for (const [name, { item }] of vault.server.vaultOf(vault.account).items) {
    if (item.kind === 'version') continue;
    all[`there ${item.kind} ${Number(item.id.slice(-4))}`] = item.gone ? 'gone' : name.startsWith('note') ? (await serverBody(vault, 'note', item.id))!.content : 'there';
  }
  for (const { id } of await getDB().getAll(STORES.SAVED_SEARCHES) as SavedSearch[]) all[`here search ${Number(id.slice(-4))}`] = true;
  return all;
}

const EXPECTED = {
  'here 1': ['text 1', []], 'here 2': ['theirs 2', []], 'here 3': ['text 3', []], 'here 4': ['text 4', []],
  'here 5': ['text 5', [], 'unsent', 'in a conflict'], 'here 6': ['text 6', ['refused 6'], 'unsent', 'in a conflict'], 'here 7': ['text 7', ['refused 7']],
  'here 10': ['theirs 10', []], 'here 11': ['text 11', []], 'here 12': ['theirs 12', []], 'here 13': ['text 13', [], 'binned'],
  'here search 20': true, 'here search 21': true,
  'there note 1': 'text 1', 'there note 2': 'theirs 2', 'there note 3': 'text 3', 'there note 4': 'text 4', 'there note 5': 'theirs 5',
  'there note 6': 'theirs 6', 'there note 7': 'text 7', 'there note 8': 'gone', 'there note 9': 'gone', 'there note 10': 'theirs 10',
  'there note 11': 'text 11', 'there note 12': 'theirs 12', 'there note 14': 'gone', 'there search 20': 'there', 'there search 21': 'there',
};

describe('one of each', () => {
  it('ends as the design says, and the next sync has nothing to do', async () => {
    await joined(await oneOfEach());
    expect(await ending()).toEqual(EXPECTED);
    vault.server.requests = [];
    await syncSealed(vault.account);
    expect(vault.server.requests.map(({ method, path }) => `${method} ${path}`)).toEqual(['GET /api/v2/vault', 'POST /api/v2/sync/pull']);
  });

  /** Everything that the vault held from before is somewhere, whatever had been done by now */
  async function nothingIsLost(): Promise<void> {
    const texts: string[] = [];
    for (const { content } of [...await getDB().getAll(STORES.NOTES), ...await getDB().getAll(STORES.NOTE_VERSIONS)] as Note[]) texts.push(await opened(content));
    for (const { conflictData } of await getDB().getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[]) if (conflictData) texts.push(await opened(conflictData.serverContent));
    for (const wanted of ['text 1', 'text 3', 'text 4', 'text 5', 'text 6', 'text 7', 'text 11', 'refused 6', 'refused 7']) expect(texts, wanted).toContain(wanted);
  }

  /** How many points there are, found by a run that nothing gets in the way of */
  async function pointsOf(): Promise<Point[]> {
    const passed: Point[] = [];
    await putRows(await oneOfEach());
    points.pass = async point => { passed.push(point); };
    vault.server.after = async () => { await points.pass?.('request'); return undefined; };
    await join(PASSWORD);
    reset();
    return passed;
  }
  const again = async () => { await closeVault(); reset(); vault = await oldVault(); };

  it('closed after every request and transaction, the next sync goes on by itself and ends the same', async () => {
    const stops = (await pointsOf()).filter(point => point !== 'reading').length;
    expect(stops).toBeGreaterThan(30);
    for (let stop = 1; stop <= stops; stop++) {
      await again();
      await putRows(await oneOfEach());
      vault.server.after = async () => { await points.pass?.('request'); return undefined; };
      closeAt(stop);
      await join(PASSWORD);
      reset();
      vault.server.after = undefined;
      await reopen();
      await nothingIsLost();
      const isIn = await syncRepository.isJoined();
      const isUnfinished = (await device())?.joinStage !== undefined;
      const { stopped } = isIn ? await syncSealed(vault.account) : await joined();
      expect([stop, stopped]).toEqual([stop, undefined]);
      if (isUnfinished) expect(await brought()).toEqual([]);
      expect([stop, await ending()]).toEqual([stop, EXPECTED]);
    }
  });

  it('somebody typing at any point of it loses nothing, and it is an edit as any other', async () => {
    const all = worthActingAt(await pointsOf());
    const ends = new Set<string>();
    for (const at of all) {
      await again();
      await putRows(await oneOfEach());
      vault.server.after = async () => { await points.pass?.('request'); return undefined; };
      let isTyped = false;
      actAt(at, async () => {
        isTyped = true;
        for (const n of [1, 2, 3, 4, 6, 7, 11]) await noteService.updateNote(ID(n), { content: `typed ${n}` });
      });
      expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
      reset();
      vault.server.after = undefined;
      if (!isTyped) continue;
      await syncSealed(vault.account);
      const end = await ending();
      for (const n of [1, 2, 3, 4, 6, 7, 11]) expect([at, n, (end[`here ${n}`] as string[])[0]]).toEqual([at, n, `typed ${n}`]);
      for (const n of [1, 3, 4, 7, 11]) expect([at, n, end[`there note ${n}`]]).toEqual([at, n, `typed ${n}`]);
      ends.add(JSON.stringify(end));
    }
    // With what came down typed over or not
    expect(ends.size).toBeLessThan(8);
  });
});

describe('while it joins', () => {
  const paused = async (rows: OldRows, path = '/api/v2/sync/pull') => {
    await putRows(rows);
    vault.server.before = async request => request.path === path ? new Response('', { status: 503 }) : undefined;
    expect(await join(PASSWORD)).toMatchObject({ state: 'stopped', reason: 'busy', sync: { stopped: 'busy' } });
    vault.server.before = undefined;
  };

  it('nothing goes up before the pull got to its end', async () => {
    await paused(await oneOfEach());
    expect(pushes(vault)).toEqual([]);
    expect((await device())!.joinStage).toBe('pull');
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    expect(await ending()).toEqual(EXPECTED);
  });

  it('a note that another device uploaded and deleted since the pull ended isn\'t brought back', async () => {
    await putRows({ notes: [await oldNote(1), await oldNote(2)] });
    await there(3, [token('only there')]);
    points.pass = async () => {
      if ((await device())?.joinStage !== 'compare') return;
      points.isClosed = true;
      points.pass = undefined;
      throw new Error('closed');
    };
    await join(PASSWORD);
    reset();
    expect(await device()).toMatchObject({ joinStage: 'compare' });
    // Not until what the account lacks is known
    expect((await device())!.lastFullPull).toBeUndefined();
    await goneThere(1, [token('gone'), hash('note 1')]);
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    expect(await note(1)).toBeUndefined();
    expect(await theirText(2)).toBe('text 2');
  });

  it('a repair waits, as the rules of a pull aren\'t those of joining', async () => {
    await paused({ notes: [await oldNote(1, { deletionHeld: undefined })] });
    await there(1, [token('other')]);
    expect(await fetchAgain('note', ID(1))).toMatchObject({ result: 'failed' });
    expect(await textOf(1)).toBe('text 1');
  });

  it('a second change of the key begins it again, with what was pulled by then', async () => {
    await there(1, [token('newer'), hash('note 1')]);
    await there(2, [token('newer'), hash('base')]);
    await there(4, [token('once')]);
    await putRows({ notes: [await oldNote(1), await oldNote(2, UNSENT), await oldNote(3)], deletions: [waitingDeletion(4)] });
    const others = await deriveSyncKeys(OTHER_SYNC_KEY);
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      vault.server.after = undefined;
      Object.assign(vault.server.vaultOf(vault.account), {
        generation: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(PASSWORD, OTHER_SYNC_KEY, 2), keyUpdatedAt: 'later', items: new Map(),
      });
      plant(await sealed(others, noteBody({ id: ID(1), content: 'theirs 1', hashChain: [token('newer'), hash('note 1')] })));
      plant(await sealed(others, noteBody({ id: ID(2), content: 'theirs 2', hashChain: [token('newer'), hash('base')] })));
      plant(await sealed(others, noteBody({ id: ID(4), content: 'theirs 4', hashChain: [token('once')] })));
      return undefined;
    };
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    vault.keys = others;
    expect(await device()).toMatchObject({ generation: 2 });
    expect(await textOf(1)).toBe('theirs 1');
    expect(await isWaiting(2)).toBe(true);
    expect(await historyOf(2)).toEqual([]);
    expect(await theirText(3)).toBe('text 3');
    expect(vault.server.held(vault.account, 'note', ID(4))).toMatchObject({ gone: true });
    expect(await brought()).toEqual([]);
  });
});

/** Version 1 changed no hash for the bin, so the note here and the one there can have one token */
describe('a note that version 1 put in the bin, open in an editor as this device joins', () => {
  const pullAll = async () => {
    await getDB().put(STORES.SEALED_SYNC, { ...await device(), cursor: '', lastFullPull: undefined } as never, 'device');
    vault.server.requests = [];
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    expect(vault.server.requests.some(({ path }) => path === '/api/v2/sync/pull')).toBe(true);
  };

  it.each([
    ['elsewhere, and it is typed in before', false, true, 'before'],
    ['elsewhere, and it is typed in as the note comes', false, true, 'during'],
    ['elsewhere, and it is typed in afterwards', false, true, 'after'],
    ['here, and it is typed in before', true, false, 'before'],
    ['here, and it is typed in as the note comes', true, false, 'during'],
    ['here, and it is typed in afterwards', true, false, 'after'],
  ])('%s: what was typed stays, and both sides agree on it after a full sync', async (_name, isBinnedHere, isBinnedThere, when) => {
    const binned = { deleted: true, deletedAt: NOW };
    await putRows({ notes: [await oldNote(1)] });
    const tab = openInTab((await noteService.getNote(ID(1)))!);
    if (isBinnedHere) await putRows({ notes: [await oldNote(1, binned)] });
    await there(1, [hash('note 1')], { content: 'text 1', tags: [], ...(isBinnedThere && binned) });

    if (when === 'before') await tab.save('typed');
    vault.server.after = async ({ path }) => {
      if (when === 'during' && path === '/api/v2/sync/pull') {
        vault.server.after = undefined;
        await tab.save('typed');
      }
      return undefined;
    };
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    vault.server.after = undefined;
    if (when === 'after') await tab.save('typed');
    await syncSealed(vault.account);
    await pullAll();

const here = (await note(1))!;
    expect([await textOf(1), await theirText(1), await isWaiting(1)]).toEqual(['typed', 'typed', false]);
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ deleted: here.deleted, contentHash: here.contentHash });
  });
});
