/** How a sealed sync reads the vault, what it asks for again, and when the records it keeps are over */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { closeVault, DAY, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, runOf, sealed, sealedDeletion, serverBody, synced, token, versionBody, type JoinedVault } from '../../test/sealedVault';
import type { Note, NoteVersion } from '../types';
import { attachmentService } from './attachmentService';
import { resolveKeepServer } from './conflictService';
import { getDB, STORES } from './db';
import { noteService } from './noteService';
import { push, sendMissing } from './sealedPush';
import { fetchAgain } from './sealedRepair';
import { syncSealed } from './sealedSync';
import { lostUploadsKey, syncRepository } from './syncRepository';

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
});

const isPut = ({ method }: FakeRequest) => method === 'PUT';
const isPush = ({ path }: FakeRequest) => path === '/api/v2/sync/push';
const isPull = ({ path }: FakeRequest) => path === '/api/v2/sync/pull';
const isItem = ({ path }: FakeRequest) => path.startsWith('/api/v2/items/');
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const file = (text: string) => attachmentService.addAttachment(new File([text], `${text}.txt`, { type: 'text/plain' }));
const version = async (noteId: string, over: Partial<NoteVersion> = {}): Promise<NoteVersion> => ({
  versionKey: ID(30), noteId, version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt('as it was'), tags: [], attachments: [], reason: 'sync',
  contentHash: token('was'), ...over,
} as NoteVersion);

describe('the vault is read', () => {
  /** What is asked of the stores that grow with the vault */
  function watched() {
    const reads: { store: string; count?: number; found: number }[] = [];
    const writing: string[][] = [];
    for (const name of ['getAll', 'getAllKeys'] as const) {
      const original = IDBObjectStore.prototype[name];
      vi.spyOn(IDBObjectStore.prototype, name).mockImplementation(function (this: IDBObjectStore, range?: IDBValidKey | IDBKeyRange | null, count?: number) {
        const request = original.call(this, range, count);
        const read = { store: `${name} ${this.name}`, count, found: 0 };
        reads.push(read);
        request.addEventListener('success', () => { read.found = (request.result as unknown[]).length; });
        return request;
      });
    }
    const begin = IDBDatabase.prototype.transaction;
    vi.spyOn(IDBDatabase.prototype, 'transaction').mockImplementation(function (this: IDBDatabase, stores: string | Iterable<string>, mode?: IDBTransactionMode) {
      if (mode === 'readwrite') writing.push([stores].flat() as string[]);
      return begin.call(this, stores, mode);
    });
    return { reads, writing };
  }

  it('in parts, and without holding up a save, when there is nothing to send', async () => {
    const [note] = [await noteService.createNote('one')];
    await synced(vault);
    const clean = (await noteOf(note.id))!;
    for (let n = 100; n < 1100; n++) await getDB().put(STORES.NOTES, { ...clean, id: ID(n) });
    await getDB().put(STORES.SEALED_SYNC, { sent: true }, 'sent:file:x');
    vault.server.requests = [];
    const { reads, writing } = watched();
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
    // Only what the vault says of the account, and where the pull has got to
    expect(writing).toHaveLength(2);
    expect(writing[0]).not.toContain('notes');
    expect(reads.filter(({ store }) => store === 'getAll notes').reduce((sum, { found }) => sum + found, 0)).toBeGreaterThanOrEqual(1001);
    for (const { store, count, found } of reads) {
      if (/notes|versions|deletions/.test(store)) expect(count, store).toBeDefined();
      expect(found, store).toBeLessThanOrEqual(5000);
      if (store === 'getAll notes') expect(count).toBeLessThanOrEqual(200);
    }
  }, 30_000);

  it('whole, though in parts: nothing between two of them is missed', async () => {
    const first = await noteService.createNote('one');
    await synced(vault);
    const clean = (await noteOf(first.id))!;
    for (let n = 100; n < 750; n++) await getDB().put(STORES.NOTES, { ...clean, id: ID(n), needsSync: n % 10 === 0 });
    const old = await file('old');
    for (let n = 1000; n < 1450; n++) {
      await getDB().put(STORES.NOTE_VERSIONS, await version(ID(100 + n % 10 * 10), { versionKey: ID(n), attachments: n === 1449 ? [old] : [] }));
    }
    vault.server.requests = [];
    await synced(vault);
    const names = pushes(vault).flat();
    expect(names.filter(name => name.startsWith('note'))).toHaveLength(65);
    expect(names.filter(name => name.startsWith('version'))).toHaveLength(450);
    expect(vault.server.requests.filter(isPut)).toHaveLength(1);
  }, 30_000);
});

describe('what is to be asked again', () => {
  const crowd = Array.from({ length: 1000 }, (_, n) => ID(1000 + n));
  /** The server says once that it lacks as many files as it can say */
  function sayMissing(times = 1) {
    let answers = 0;
    vault.server.after = async (request, response) =>
      isPush(request) && ++answers <= times ? json({ ...await response.json() as object, missingBlobs: crowd }) : undefined;
  }

  it('is kept by its name and token only', async () => {
    const note = await noteService.createNote('with a file', [], { attachments: [await file('one')] });
    sayMissing();
    const run = await runOf(vault);
    await push(run);
    expect(run.askAgain).toEqual([{ kind: 'note', id: note.id, token: note.contentHash }]);
    await sendMissing(run);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false });
  });

  it('goes up as it is by then', async () => {
    const note = await noteService.createNote('with a file', [], { attachments: [await file('one')] });
    sayMissing();
    const run = await runOf(vault);
    await push(run);
    await noteService.updateNote(note.id, { content: 'typed since' });
    await sendMissing(run);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'typed since' });
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false });
  });

  it('is over with the item', async () => {
    const note = await noteService.createNote('with a file', [], { attachments: [await file('one')] });
    await synced(vault);
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id, { attachments: note.attachments }));
    sayMissing();
    const run = await runOf(vault);
    await push(run);
    expect(run.askAgain).toEqual([{ kind: 'version', id: ID(30), token: token('was') }]);
    await getDB().delete(STORES.NOTE_VERSIONS, ID(30));
    vault.server.requests = [];
    await sendMissing(run);
    expect(pushes(vault)).toEqual([]);
  });

  it('doesn\'t go up if there is nothing to send of it any more', async () => {
    const [clean, other] = [await noteService.createNote('one'), await noteService.createNote('two')];
    await synced(vault);
    await getDB().put(STORES.NOTE_VERSIONS, await version(clean.id));
    await synced(vault);
    await noteService.updateNote(other.id, { content: 'mine' });
    await getDB().put(STORES.SYNC_METADATA, { noteId: other.id, lastSyncStatus: 'conflict' } as never, `note:${other.id}`);
    vault.server.requests = [];
    const run = await runOf(vault);
    run.askAgain = [
      { kind: 'note', id: clean.id, token: clean.contentHash! }, { kind: 'note', id: other.id, token: other.contentHash! }, { kind: 'version', id: ID(30), token: token('was') },
    ];
    await sendMissing(run);
    expect(pushes(vault)).toEqual([]);
  });

  it('is left for the next sync if it was changed as the last answer came', async () => {
    const note = await noteService.createNote('with a file', [], { attachments: [await file('one')] });
    sayMissing(2);
    const inner = vault.server.after!;
    let answers = 0;
    vault.server.after = async (request, response) => {
      if (isPush(request) && ++answers === 2) await noteService.updateNote(note.id, { content: 'typed since' });
      return inner(request, response);
    };
    const run = await runOf(vault);
    await push(run);
    await sendMissing(run);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true });
  });
});

describe('a record of what isn\'t in step', () => {
  it('of a note is over once the server\'s side was taken', async () => {
    const note = await noteService.createNote('base');
    await synced(vault);
    await noteService.updateNote(note.id, { content: 'mine' });
    vault.server.isBad = ({ kind }) => kind === 'note';
    expect((await syncSealed(vault.account)).heldBack).toHaveLength(1);
    vault.server.isBad = () => false;
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, hashChain: [token('theirs'), note.contentHash!] })));
    expect((await synced(vault)).heldBack).toHaveLength(1); // It waits for the person, and is still not there
    await resolveKeepServer(note.id);
    expect((await synced(vault)).heldBack).toEqual([]);
    expect(await syncRepository.getHeldBack()).toEqual([]);
  });

  it.each<[string, (note: Note) => [string, object][], boolean]>([
    ['a version that the server has by now', note => [[`held:version:${note.id}`, { kind: 'version', id: note.id }], [`sent:version:${note.id}`, { sent: true }]], true],
    ['a file that it has by now', () => [[`held:file:${ID(61)}`, { kind: 'file', id: ID(61) }], [`sent:file:${ID(61)}`, { sent: true }]], true],
    ['a file that it hasn\'t', () => [[`held:file:${ID(61)}`, { kind: 'file', id: ID(61) }]], false],
    ['a note whose deletion waits', () => [[`held:note:${ID(62)}`, { kind: 'note', id: ID(62) }]], false],
    ['a note whose deletion is there', () => [[`held:note:${ID(63)}`, { kind: 'note', id: ID(63) }]], true],
    ['a note that was never deleted, and isn\'t here', () => [[`held:note:${ID(64)}`, { kind: 'note', id: ID(64) }]], true],
    ['a bad copy that this device\'s was put over', note => [[`unverified:note:${note.id}`, { kind: 'note', id: note.id, rev: 'x', reason: 'sealed', isReplaced: true }]], true],
  ])('of %s is over or not (%#)', async (_what, records, isOver) => {
    const note = await noteService.createNote('one');
    await synced(vault);
    const held = { filename: 'a', mimeType: 'x', size: 1, createdAt: EARLIER, id: ID(61), data: ID(61) };
    await getDB().put(STORES.NOTES, { ...(await noteOf(note.id))!, attachments: [held] });
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id, { versionKey: note.id }));
    for (const [id, synced] of [[ID(62), false], [ID(63), true]] as const) {
      await getDB().put(STORES.DELETIONS, { id, kind: 'note', deletedAt: NOW, synced, token: token('gone'), chain: [token('gone')] });
    }
    const [[key]] = records(note);
    for (const [name, record] of records(note)) await getDB().put(STORES.SEALED_SYNC, { reason: 'x', at: NOW, ...record } as never, name);
    vault.server.before = async () => json({}, 500); // Nothing that a sync does settles them then
    await syncSealed(vault.account);
    expect(await getDB().getKey(STORES.SEALED_SYNC, key)).toBe(isOver ? undefined : key);
  });

  it('of a version is over with the version', async () => {
    const note = await noteService.createNote('base');
    await synced(vault);
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id));
    vault.server.isBad = () => true;
    expect((await syncSealed(vault.account)).heldBack).toMatchObject([{ kind: 'version' }]);
    expect((await syncSealed(vault.account)).heldBack).toHaveLength(1);
    await getDB().delete(STORES.NOTE_VERSIONS, ID(30));
    expect((await synced(vault)).heldBack).toEqual([]);
  });

  it('of a file is over once nothing names it, but not while an old version does', async () => {
    const [big, lost] = [await file('big'), await file('lost')];
    const note = await noteService.createNote('with files', [], { attachments: [big] });
    const other = await noteService.createNote('other', [], { attachments: [lost] });
    vault.server.before = async request => {
      if (!isPut(request)) return undefined;
      return request.path.endsWith(big.id) ? json({}, 413) : json({}, 500);
    };
    expect((await syncSealed(vault.account)).heldBack).toMatchObject([{ kind: 'file', id: big.id }]);
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id, { attachments: [big] }));
    await noteService.updateNote(note.id, { attachments: [] });
    expect(await getDB().get(STORES.SEALED_SYNC, lostUploadsKey(lost.id))).toEqual({ lost: 1 });
    await noteService.permanentlyDeleteNote(other.id);
    expect((await synced(vault)).heldBack).toMatchObject([{ kind: 'file', id: big.id }]);
    expect(await getDB().get(STORES.SEALED_SYNC, lostUploadsKey(lost.id))).toBeUndefined();
    // In the same sync in which another device deletes the note
    const head = await serverBody(vault, 'note', note.id);
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), ...head!.hashChain]));
    expect((await synced(vault)).heldBack).toEqual([]);
    expect(await syncRepository.getHeldBack()).toEqual([]);
  });

  describe('of a bad copy of a version', () => {
    async function badVersion(isItem: boolean): Promise<Note> {
      const { id } = await noteService.createNote('one');
      await synced(vault);
      const item = await sealed(vault.keys, versionBody({ noteId: id }));
      vault.server.plant(vault.account, isItem ? { ...item, data: item.data.replace(/^..../, 'AAAA') } : { ...item, ancestors: 'none' as never });
      expect((await synced(vault)).unverified).toMatchObject([{ kind: 'version', id: ID(30) }]);
      expect((await synced(vault)).unverified).toHaveLength(1);
      return (await noteOf(id))!;
    }

    it.each([true, false])('is over once another device has deleted the note (an item: %s)', async isItem => {
      const note = await badVersion(isItem);
      vault.server.vaultOf(vault.account).items.delete(`version ${ID(30)}`);
      vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), ...note.hashChain!]));
      expect((await synced(vault)).unverified).toEqual([]);
      expect(await syncRepository.getUnverified()).toEqual([]);
    });

    it('is over once the note was deleted for good here', async () => {
      const note = await badVersion(true);
      await noteService.permanentlyDeleteNote(note.id);
      expect((await synced(vault)).unverified).toEqual([]);
    });

    it('is over with the note too if it was found by asking for the version', async () => {
      const note = await badVersion(true);
      await getDB().delete(STORES.SEALED_SYNC, `unverified:version:${ID(30)}`);
      expect((await fetchAgain('version', ID(30))).result).toBe('failed');
      expect((await synced(vault)).unverified).toHaveLength(1);
      await noteService.permanentlyDeleteNote(note.id);
      expect((await synced(vault)).unverified).toEqual([]);
    });

    it('stays if the note may be still to come in a later round, as in the first', async () => {
      const mine = await noteService.createNote('mine');
      await synced(vault);
      let pulls = 0;
      vault.server.before = async request => {
        if (!isPull(request)) return undefined;
        pulls++;
        if (pulls === 1) {
          // Brings another round, in which there is more than a page
          vault.server.plant(vault.account, await sealedDeletion(vault.keys, mine.id, [token('gone'), ...(await noteOf(mine.id))!.hashChain!]));
          await noteService.updateNote(mine.id, { content: 'typed meanwhile' });
        }
        if (pulls === 2) {
          const item = await sealed(vault.keys, versionBody({ noteId: ID(1) }));
          vault.server.plant(vault.account, { ...item, data: item.data.replace(/^..../, 'AAAA') });
          for (let n = 0; n < 120; n++) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(500 + n) })));
        }
        return pulls === 3 ? json({}, 500) : undefined;
      };
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true, unverified: [{ kind: 'version' }] });
    });

    it('stays while the note may be still to come, or didn\'t open either', async () => {
      const spoilt = async (item: ReturnType<typeof sealed>) => ({ ...await item, data: (await item).data.replace(/^..../, 'AAAA') });
      vault.server.plant(vault.account, await spoilt(sealed(vault.keys, versionBody({ noteId: ID(1) }))));
      for (let n = 0; n < 120; n++) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(500 + n) })));
      vault.server.plant(vault.account, await spoilt(sealed(vault.keys, noteBody())));
      let pulls = 0;
      vault.server.before = async request => isPull(request) && ++pulls === 2 ? json({}, 500) : undefined;
      expect((await syncSealed(vault.account)).unverified).toMatchObject([{ kind: 'version' }]);
      const { unverified } = await synced(vault);
      expect(unverified.map(({ kind }) => kind).sort()).toEqual(['note', 'version']);
    });
  });

  it('of an answer that was no answer is over once nothing is unsent, but of a copy that doesn\'t open only once a good one comes', async () => {
    const [one, two] = [await noteService.createNote('one'), await noteService.createNote('two')];
    await synced(vault);
    await getDB().put(STORES.SEALED_SYNC, { kind: 'note', id: one.id, reason: 'contradiction' }, `unverified:note:${one.id}`);
    await getDB().put(STORES.SEALED_SYNC, { kind: 'note', id: two.id, rev: 'x', reason: 'sealed' }, `unverified:note:${two.id}`);
    await getDB().put(STORES.SEALED_SYNC, { kind: 'file', id: ID(60), reason: 'sealed' }, `unverified:file:${ID(60)}`);
    expect((await synced(vault)).unverified.map(({ id }) => id)).toEqual([two.id]);
  });
});

describe('a version that the server skips though its note is in step', () => {
  async function skipped(): Promise<Note> {
    const note = await noteService.createNote('mine');
    await synced(vault);
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id));
    vault.server.requests = [];
    return (await noteOf(note.id))!;
  }

  it('says that the server lost the note, which goes up again as it was, with its versions', async () => {
    const note = await skipped();
    vault.server.vaultOf(vault.account).items.clear();
    await synced(vault);
    expect((await noteOf(note.id))!.contentHash).toBe(note.contentHash);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'mine', contentHash: note.contentHash });
    expect(vault.server.held(vault.account, 'version', ID(30))).toBeDefined();
    // Asked for once, and never before the pull
    const kinds = vault.server.requests.map(request => isPull(request) ? 'pull' : isItem(request) ? 'item' : isPush(request) ? 'push' : '').filter(Boolean);
    expect(kinds).toEqual(['push', 'pull', 'item', 'push', 'pull']);
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('or has its deletion, which the pull brings, and nothing comes back', async () => {
    const note = await skipped();
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
    await synced(vault);
    expect(await noteOf(note.id)).toBeUndefined();
    expect(vault.server.requests.filter(isItem)).toEqual([]);
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
  });

  it('or a deletion that no pull brought, which counts by the same rules', async () => {
    const note = await skipped();
    const gone = await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]);
    vault.server.plant(vault.account, gone);
    vault.server.after = async request => isPull(request) ? json({ items: [], nextCursor: 'x', hasMore: false, remaining: 0, inboxCount: 0 }) : undefined;
    await synced(vault);
    expect(await noteOf(note.id)).toBeUndefined();
    expect(await syncRepository.getUnverified()).toEqual([]);
  });

  it('leaves the note alone if it is changed while the server is asked', async () => {
    const note = await skipped();
    vault.server.vaultOf(vault.account).items.clear();
    vault.server.after = async request => {
      if (isItem(request)) await noteService.updateNote(note.id, { content: 'typed since' });
      return isPush(request) && vault.server.requests.some(isItem) ? json({}, 500) : undefined;
    };
    await syncSealed(vault.account);
    // As any other change on top of what the server had taken
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true, serverHash: note.contentHash });
  });

  it('is known to be nowhere, even if the sync ends there', async () => {
    const note = await skipped();
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id, { versionKey: ID(31) }));
    await getDB().put(STORES.SEALED_SYNC, { sent: true }, `sent:version:${ID(31)}`);
    vault.server.vaultOf(vault.account).items.clear();
    vault.server.before = async request => isPush(request) && vault.server.requests.some(isItem) ? json({}, 500) : undefined;
    expect((await syncSealed(vault.account)).stopped).toBe('serverError');
    const stored = await noteOf(note.id);
    expect(stored).toMatchObject({ needsSync: true, contentHash: note.contentHash });
    expect(stored!.serverHash).toBeUndefined();
    vault.server.before = undefined;
    await synced(vault);
    // Those that it was known to have as well
    expect(vault.server.held(vault.account, 'version', ID(31))).toBeDefined();
  });

  it('is told as lost if a deletion wins before it has gone up again that doesn\'t know it', async () => {
    const note = await skipped();
    vault.server.vaultOf(vault.account).items.clear();
    vault.server.before = async request => isPush(request) && vault.server.requests.some(isItem) ? json({}, 500) : undefined;
    expect((await syncSealed(vault.account)).lostByServer).toEqual([]);
    vault.server.before = undefined;
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone')]));
    expect((await synced(vault)).lostByServer).toEqual([note.id]);
    expect(await noteOf(note.id)).toMatchObject({ deleted: true, deletionHeld: true });
  });

  it('is no change of the note, so a deletion that comes before it has gone up again takes it', async () => {
    const note = await skipped();
    vault.server.vaultOf(vault.account).items.clear();
    vault.server.before = async request => isPush(request) && vault.server.requests.some(isItem) ? json({}, 500) : undefined;
    expect((await syncSealed(vault.account)).stopped).toBe('serverError');
    vault.server.before = undefined;
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
    await synced(vault);
    expect(await noteOf(note.id)).toBeUndefined();
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
  });

  it('says nothing if the note isn\'t there yet, as that is known', async () => {
    const note = await noteService.createNote('mine');
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id));
    vault.server.isBad = ({ kind }) => kind === 'note';
    await syncSealed(vault.account);
    expect(vault.server.requests.filter(isItem)).toEqual([]);
  });

  it('is asked about no more if the note was changed meanwhile', async () => {
    const note = await skipped();
    vault.server.vaultOf(vault.account).items.clear();
    vault.server.after = async request => {
      if (isPull(request)) {
        vault.server.after = undefined;
        await noteService.updateNote(note.id, { content: 'typed since' });
      }
      return undefined;
    };
    await synced(vault);
    expect(vault.server.requests.filter(isItem)).toEqual([]);
  });

  it('of a server that has the note all the same is asked about once in a sync', async () => {
    const note = await skipped();
    const isSkipping = (request: FakeRequest) => isPush(request)
      ? json({ accepted: [], rejected: [], skipped: [{ kind: 'version', id: ID(30) }], missingBlobs: [] }) : undefined;
    vault.server.before = async request => isSkipping(request);
    expect((await synced(vault)).unverified).toEqual([{ kind: 'version', id: ID(30), reason: 'noHead' }]);
    expect(vault.server.requests.filter(isItem)).toHaveLength(1);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false });

    // It is tried again the next time, and then it is over
    vault.server.requests = [];
    expect((await synced(vault)).unverified).toHaveLength(1);
    expect(pushes(vault)).toEqual([[`version ${ID(30)}`]]);
    vault.server.before = undefined;
    vault.server.requests = [];
    expect((await synced(vault)).unverified).toEqual([]);
    expect(pushes(vault)).toEqual([[`version ${ID(30)}`]]);
  });

  it('is named with every other of its note', async () => {
    const note = await skipped();
    await getDB().put(STORES.NOTE_VERSIONS, await version(note.id, { versionKey: ID(31) }));
    const all = [30, 31].map(n => ({ kind: 'version' as const, id: ID(n) }));
    vault.server.before = async request => isPush(request) ? json({ accepted: [], rejected: [], skipped: all, missingBlobs: [] }) : undefined;
    expect((await synced(vault)).unverified).toEqual(all.map(name => ({ ...name, reason: 'noHead' })));
    expect(vault.server.requests.filter(isItem)).toHaveLength(1);
  });

  it('isn\'t named if its note is held in the bin for a deletion that was found by asking', async () => {
    const note = await skipped();
    for (let n = 0; n < 11; n++) await noteService.createNote(`other ${n}`);
    await synced(vault);
    await getDB().delete(STORES.SEALED_SYNC, `sent:version:${ID(30)}`);
    // Enough others go in the same sync that the guard holds this one
    const live = (await getDB().getAll(STORES.NOTES)).filter(({ id }) => id !== note.id);
    for (const { id, contentHash } of live) vault.server.plant(vault.account, await sealedDeletion(vault.keys, id, [token('gone'), contentHash!]));
    vault.server.after = async request => {
      if (!isPull(request)) return undefined;
      vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
      vault.server.after = undefined;
      return undefined;
    };
    vault.server.before = async request => isPush(request)
      ? json({ accepted: [], rejected: [], skipped: [{ kind: 'version', id: ID(30) }], missingBlobs: [] }) : undefined;
    const outcome = await synced(vault);
    expect(vault.server.requests.filter(isItem)).toHaveLength(1);
    expect(await noteOf(note.id)).toMatchObject({ deletionHeld: true });
    expect(outcome.unverified).toEqual([]);
  });

  it('isn\'t named if the note is changed while the server is asked, as its next push says more', async () => {
    const note = await skipped();
    let isSkipped = false;
    vault.server.before = async request => {
      if (!isPush(request) || isSkipped) return undefined;
      isSkipped = true;
      return json({ accepted: [], rejected: [], skipped: [{ kind: 'version', id: ID(30) }], missingBlobs: [] });
    };
    vault.server.after = async request => {
      if (isItem(request)) await noteService.updateNote(note.id, { content: 'typed since' });
      return undefined;
    };
    expect((await synced(vault)).unverified).toEqual([]);
    expect(vault.server.requests.filter(isItem)).toHaveLength(1);
    await synced(vault);
    expect(vault.server.held(vault.account, 'version', ID(30))).toBeDefined();
  });

  it('is named no more once its note is held in the bin, as it isn\'t sent then, and goes up if that is restored', async () => {
    const note = await skipped();
    vault.server.before = async request => isPush(request)
      ? json({ accepted: [], rejected: [], skipped: [{ kind: 'version', id: ID(30) }], missingBlobs: [] }) : undefined;
    expect((await synced(vault)).unverified).toHaveLength(1);
    vault.server.before = undefined;
    // Of a chain without the state that the server had taken, so it is held
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone')]));
    // The version is tried before the pull brings that
    vault.server.isBad = ({ kind }) => kind === 'version';
    await synced(vault);
    expect(await noteOf(note.id)).toMatchObject({ deletionHeld: true });
    vault.server.isBad = () => false;
    for (let n = 0; n < 2; n++) expect(await synced(vault)).toMatchObject({ unverified: [], heldBack: [] });
    await noteService.restoreNote(note.id);
    await synced(vault);
    expect(vault.server.held(vault.account, 'version', ID(30))).toBeDefined();
  });

  it('of a server that takes the note and still says that it lacks it is asked about once too', async () => {
    await skipped();
    vault.server.after = async (request, response) => {
      if (isItem(request)) return json({}, 404);
      if (!isPush(request)) return undefined;
      const { accepted } = await response.json() as { accepted: { kind: string; id: string }[] };
      const isVersion = ({ kind }: { kind: string }) => kind === 'version';
      return json({ accepted: accepted.filter(item => !isVersion(item)), rejected: [], skipped: accepted.filter(isVersion).map(({ kind, id }) => ({ kind, id })), missingBlobs: [] });
    };
    expect((await synced(vault)).unverified).toEqual([{ kind: 'version', id: ID(30), reason: 'noHead' }]);
    expect(vault.server.requests.filter(isItem)).toHaveLength(1);
    expect(pushes(vault).flat().filter(name => name.startsWith('version'))).toHaveLength(2);
  });
});

it('a day later, what was held back and is over is not tried again', async () => {
  const note = await noteService.createNote('with a file', [], { attachments: [await file('big')] });
  vault.server.before = async request => isPut(request) ? json({}, 413) : undefined;
  await synced(vault);
  await noteService.permanentlyDeleteNote(note.id);
  await synced(vault);
  vi.setSystemTime(new Date(Date.parse(NOW) + DAY));
  vault.server.requests = [];
  expect((await synced(vault)).heldBack).toEqual([]);
  expect(vault.server.requests.filter(isPut)).toEqual([]);
});
