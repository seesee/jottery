/**
 * A server that isn't honest about a move. It can spoil one, and keep the account from being moved.
 * Nothing that it says may have this device join what it didn't make, give a key away, leave
 * anything behind unasked, or forget what only it has.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { agreeing, bytesOf, oldBlob, oldWorld, openAccount, plantMuch, quickPasswords, rowsLeft, sealedWorld, type OldWorld } from '../../test/movingVault';
import { USER, wrappedFor } from '../../test/oldVault';
import { OTHER_SYNC_KEY, PASSWORD, SYNC_KEY } from '../../test/secrets';
import { closeVault, ID, synced, type JoinedVault } from '../../test/sealedVault';
import { noteService } from './noteService';
import { deriveSyncKeys, sealBlob, unwrapSyncKey, wrapSyncKey } from './sealedFormat';
import { giveUpMove, runMove, type MoveOptions } from './sealedMove';
import { pagesAfter, type MoveSource } from './sealedMoveSource';
import { syncRepository } from './syncRepository';

beforeEach(() => quickPasswords());
afterEach(async () => { await closeVault(); vi.restoreAllMocks(); });

const pace = { now: () => 0, wait: async () => {} };
const run = async (purpose: MoveOptions['purpose']) => {
  const outcome = await runMove({ purpose, password: PASSWORD, pace, sync: async () => {} });
  if ('error' in outcome) throw outcome.error;
  return outcome;
};
const MOVE = '/api/v2/vault/next';
const isCommit = ({ path }: FakeRequest) => path === `${MOVE}/commit`;
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const leftBehind = ({ server }: JoinedVault) => server.requests.filter(isCommit).map(({ body }) => (body as { leftBehind: unknown }).leftBehind);
const NOTHING = { items: [], blobs: [] };

/** Change what the server says to some requests */
const rewrite = ({ server }: JoinedVault, is: (request: FakeRequest) => boolean, change: (said: never, request: FakeRequest) => unknown) => {
  server.after = async (request, response) => is(request) && response.ok ? json(change(await response.json() as never, request), response.status) : undefined;
};

describe.each(['upgrade', 'replaceKey'] as const)('%s', purpose => {
  let world: JoinedVault;
  let mine: string;
  let before: unknown;
  const device = async () => ({ device: await syncRepository.getSealedDevice(), notes: (await noteService.getAllNotes()).map(({ id, content }) => [id, content]) });
  beforeEach(async () => {
    world = purpose === 'upgrade' ? await oldWorld() : await sealedWorld();
    if (purpose === 'upgrade') await plantMuch(world as OldWorld);
    else await synced(world);
    ({ id: mine } = await noteService.createNote('only here', []));
    before = await device();
    world.server.requests = [];
  });
  /** This device is where it was, with the key that it made */
  const expectUntouched = async () => {
    expect(await device()).toEqual(before);
    expect(await syncRepository.getMove()).toMatchObject({ purpose, moveId: expect.any(String) });
  };

  it('a commit that it says it made and didn\'t', async () => {
    world.server.before = async request => isCommit(request) ? json({ generation: purpose === 'upgrade' ? 1 : 2, keyUpdatedAt: 'now' }) : undefined;
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'notCommitted' });
    await expectUntouched();
    world.server.before = undefined;
    expect(await run(purpose)).toMatchObject({ state: 'done', join: { state: 'joined' } });
    await openAccount(world.server, world.account);
  });

  it('a commit under a key that isn\'t this device\'s: it doesn\'t join, and doesn\'t send its own', async () => {
    const { server, account } = world;
    const generation = purpose === 'upgrade' ? 1 : 2;
    server.before = async request => {
      if (!isCommit(request)) return undefined;
      Object.assign(server.vaultOf(account), {
        state: 'ready', generation, keyId: (await deriveSyncKeys(OTHER_SYNC_KEY)).keyId, wrappedKey: await wrappedFor(PASSWORD, OTHER_SYNC_KEY, generation),
      });
      server.requests = [];
      return json({ generation, keyUpdatedAt: 'now' });
    };
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'notCommitted' });
    await expectUntouched();
    expect(server.requests.filter(({ method }) => method !== 'GET')).toEqual([]);
  });

  it('a later generation for this device\'s key: the key opens nothing under that', async () => {
    const { server } = world;
    rewrite(world, ({ path, method }) => path === '/api/v2/vault' && method === 'GET', (said: { state: string; generation: number; keyId: string }) =>
      said.generation === (purpose === 'upgrade' ? 1 : 2) ? { ...said, generation: 7 } : said);
    const outcome = await run(purpose);
    expect(outcome.state).toBe('stopped');
    await expectUntouched();
    expect(server.requests.filter(({ method, path }) => method === 'PUT' && path.endsWith('/key'))).toEqual([]);
  });

  it('another wrapped key for the copy that this device sent: it isn\'t joined with', async () => {
    const { server, account } = world;
    server.after = async request => {
      if (!isCommit(request)) return undefined;
      const vault = server.vaultOf(account);
      if (vault.move || vault.generation !== (purpose === 'upgrade' ? 1 : 2)) return undefined;
      vault.wrappedKey = await wrapSyncKey(OTHER_SYNC_KEY, PASSWORD, USER, vault.generation);
      return undefined;
    };
    await run(purpose);
    const opened = await syncRepository.openDevice();
    if (opened && opened.device.generation === server.vaultOf(account).generation) {
      // In with the key that it made, never with theirs
      expect(opened.syncKey).not.toEqual(OTHER_SYNC_KEY);
      expect(opened.device.keyId).toBe(server.vaultOf(account).keyId);
    }
    expect((await noteService.getNote(mine))?.content).toBe('only here');
  });

  it('names as lacking that it never had: nothing is left behind for that, and it ends', async () => {
    world.server.before = async request => isCommit(request)
      ? json({ error: 'no', code: 'copy_incomplete', absent: { items: [{ kind: 'note', id: ID(777) }], blobs: [ID(778)] } }, 409) : undefined;
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
    expect(leftBehind(world)).toEqual(Array.from({ length: 10 }, () => NOTHING));
    await expectUntouched();
  });

  it('names as lacking what the person agreed to leave: it ends, however often', async () => {
    const { server, account } = world;
    const held = server.vaultOf(account).items.get(`note ${ID(1)}`);
    if (held) held.item = { ...held.item, data: btoa('x'.repeat(60)) };
    else (world as OldWorld).old.notes.get(ID(1))!.content = '{}';
    let commits = 0;
    server.before = async request => isCommit(request) && ++commits < 50
      ? json({ error: 'no', code: 'copy_incomplete', absent: { items: [{ kind: 'note', id: ID(1) }], blobs: [] } }, 409) : undefined;
    const { outcome, agreed } = await agreeing(each => runMove({ purpose, password: PASSWORD, pace, sync: async () => {}, agreed: each }));
    expect(agreed.map(({ name }) => name)).toEqual([`note:${ID(1)}`]);
    expect(outcome).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
    expect(commits).toBe(10);
  });

  it('names as lacking, again and again, a file that was there: that counts once', async () => {
    const { server, account } = world;
    if (purpose === 'upgrade') (world as OldWorld).old.blobs.set(ID(90), await oldBlob(bytesOf('a file')));
    else server.vaultOf(account).blobs.set(ID(90), await sealBlob(await deriveSyncKeys(SYNC_KEY), ID(90), bytesOf('a file')));
    let commits = 0;
    server.before = async request => isCommit(request) && ++commits < 50
      ? json({ error: 'no', code: 'copy_incomplete', absent: { items: [], blobs: [ID(90)] } }, 409) : undefined;
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
    expect(commits).toBe(11);
  });

  it('a copy that loses whatever it is sent: it ends, and is never committed', async () => {
    rewrite(world, ({ path, method }) => path === MOVE && method === 'GET', (said: { items: unknown[] }) => ({ ...said, items: said.items.slice(1) }));
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
    expect(leftBehind(world)).toEqual([]);
    await expectUntouched();
  });

  it('a copy with things that nobody sent: the whole account is in it all the same', async () => {
    const { server, account } = world;
    server.before = async ({ path, method }) => {
      const { move } = server.vaultOf(account);
      if (path === MOVE && method === 'GET' && move?.items.size) move.items.set(`note ${ID(666)}`, { ...[...move.items.values()][0], id: ID(666) } as never);
      return undefined;
    };
    expect(await run(purpose)).toMatchObject({ state: 'done' });
    const vault = server.vaultOf(account);
    vault.items.delete(`note ${ID(666)}`);
    expect((await openAccount(server, account)).items.has(`note ${ID(1)}`)).toBe(true);
    expect((await noteService.getNote(mine))?.content).toBe('only here');
  });

  it('the list of another move: nothing is committed on the strength of it', async () => {
    rewrite(world, ({ path, method }) => path.startsWith(MOVE) && method === 'GET',
      (said: { items: unknown[]; moveId: string }) => said.items.length ? { ...said, moveId: 'another' } : said);
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'keepsChanging' });
    expect(leftBehind(world)).toEqual([]);
    expect(await device()).toEqual(before);
  });

  it('pages that go round for ever', async () => {
    let n = 0;
    rewrite(world, ({ path }) => path.endsWith('/sync/pull'), (said: object) => ({ ...said, nextCursor: `round.${++n % 3}`, hasMore: true }));
    world.server.before = async request => {
      if (request.path.endsWith('/sync/pull')) (request.body as { cursor: string }).cursor = '';
      return undefined;
    };
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'unreadableReply' });
    expect(world.server.requests.length).toBeLessThan(60);
  });

  it('a list without an end', async () => {
    let n = 0;
    rewrite(world, ({ path, method }) => path.startsWith(MOVE) && method === 'GET', (said: { items: unknown[] }) => said.items.length === 0 ? said
      : { ...said, items: Array.from({ length: 1000 }, () => ({ kind: 'note', id: crypto.randomUUID(), rev: 'x'.repeat(22) })), after: `further.${++n}` });
    const { fetch } = world.server;
    vi.stubGlobal('fetch', (url: string, init: RequestInit) => fetch(String(url).replace(/\?after=further.*/, ''), init));
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'unreadableReply' });
    expect(n).toBeLessThan(15);
  });

  it('the same list for ever, each time as the next', async () => {
    let n = 0;
    world.server.before = async ({ path }) => path.startsWith(MOVE) && n > 50 ? json({}, 400) : undefined;
    rewrite(world, ({ path, method }) => path.startsWith(MOVE) && method === 'GET', (said: { items: object[] }) => said.items.length === 0 ? said
      : { ...said, items: Array.from({ length: 1000 }, () => said.items[0]), after: `again.${++n}` });
    const { fetch } = world.server;
    vi.stubGlobal('fetch', (url: string, init: RequestInit) => fetch(String(url).replace(/\?after=again.*/, ''), init));
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'unreadableReply' });
    expect(n).toBeLessThan(15);
  });

  it('a list that goes round for ever', async () => {
    let n = 0;
    world.server.before = async ({ path }) => path.startsWith(MOVE) && n > 1000 ? json({}, 400) : undefined;
    rewrite(world, ({ path, method }) => path.startsWith(MOVE) && method === 'GET', (said: { items: unknown[] }) => said.items.length ? { ...said, after: `round.${++n % 3}` } : said);
    // A cursor of its own making is refused by the fake server, so it is taken off
    const { fetch } = world.server;
    vi.stubGlobal('fetch', (url: string, init: RequestInit) => fetch(String(url).replace(/\?after=round.*/, ''), init));
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'unreadableReply' });
    expect(n).toBeLessThan(10);
  });

  it('a move of a generation that the account has had', async () => {
    rewrite(world, ({ path, method }) => path === MOVE && method === 'POST', (said: object) => ({ ...said, generation: purpose === 'upgrade' ? 0 : 1 }));
    expect(await run(purpose)).toEqual({ state: 'stopped', reason: 'unreadableReply' });
    expect(await rowsLeft()).toBe(0);
  });

  it('another move each time that it is asked', async () => {
    let n = 0;
    rewrite(world, ({ path, method }) => path === MOVE && method === 'POST', (said: object) => ({ ...said, moveId: `another-${++n}` }));
    const outcome = await run(purpose);
    expect(outcome).toMatchObject({ state: 'stopped' });
    expect(n).toBeLessThan(10);
    expect(await device()).toEqual(before);
  });

  it('an end to a move that went through: it says so, and the key is kept', async () => {
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.before = async () => { throw new TypeError('offline'); };
      return json({}, 500);
    };
    await run(purpose);
    world.server.before = world.server.after = undefined;
    const record = (await syncRepository.getMove())!;
    // At first it says that nothing came of the commit
    let isFirst = true;
    world.server.after = async ({ path, method }) => {
      if (path !== '/api/v2/vault' || method !== 'GET' || !isFirst) return undefined;
      isFirst = false;
      const { generation, keyId } = record;
      return json(purpose === 'upgrade' ? { state: 'legacy', generation: 0, move: null, bytesUsed: 0, quotaBytes: 1000 } : {
        state: 'ready', generation: generation - 1, keyId: (await deriveSyncKeys(SYNC_KEY)).keyId, wrappedKey: await wrappedFor(PASSWORD), keyUpdatedAt: 'first', move: null, was: keyId,
      });
    };
    const gaveUp = await giveUpMove(record.moveId!, { pace });
    expect(['committed', 'stopped']).toContain(gaveUp.state);
    expect(await syncRepository.getMove()).toMatchObject({ keyId: record.keyId });
  });

  it('a key that this device never made is never given to the account', async () => {
    expect(await run(purpose)).toMatchObject({ state: 'done' });
    const { wrappedKey, generation, keyId } = world.server.vaultOf(world.account);
    const sent = world.server.requests.filter(({ method, path }) => method !== 'GET' && (isCommit({ path } as FakeRequest) || path.endsWith('/key')));
    for (const { body } of sent) expect(await deriveSyncKeys(await unwrapSyncKey((body as { wrappedKey: string }).wrappedKey, PASSWORD, USER, generation))).toMatchObject({ keyId });
    expect((await syncRepository.openDevice())!.syncKey).toEqual(await unwrapSyncKey(wrappedKey, PASSWORD, USER, generation));
  });
});

it('an account of version 1 that lacks another file at each commit: it ends after a hundred', async () => {
  const world = await oldWorld();
  let commits = 0;
  world.server.before = async request => {
    if (!isCommit(request)) return undefined;
    commits++;
    const id = crypto.randomUUID();
    world.old.blobs.set(id, await oldBlob(bytesOf('x')));
    return json({ error: 'no', code: 'copy_incomplete', absent: { items: [], blobs: [id] } }, 409);
  };
  expect(await run('upgrade')).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
  expect(commits).toBe(100);
});

it.each([
  ['of an account of version 1, which has only its notes counted', true, 5_000, 1_001_000],
  ['of a sealed account', undefined, 100, 10_200],
])('pages without an end, %s: no more is read than an honest server can have', async (_which, countsNotesOnly, size, most) => {
  let n = 0;
  const source = {
    ...(countsNotesOnly && { countsNotesOnly }),
    page: async () => ({ items: Array.from({ length: size }), nextCursor: `further ${++n}`, hasMore: true, counted: countsNotesOnly ? 0 : size, remaining: 0 }),
  } as unknown as MoveSource;
  const read = async () => { for await (const _page of pagesAfter(source, '')) { /* as the move reads them */ } };
  await expect(read()).rejects.toMatchObject({ reason: 'unreadable_reply' });
  expect(n * size).toBeLessThanOrEqual(most + size);
});
