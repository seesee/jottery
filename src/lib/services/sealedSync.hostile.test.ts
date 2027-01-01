/**
 * A sealed sync with a server that lies, in one way at a time, always to the same vault. After each
 * nothing is lost, nothing goes up that nobody wrote, the sync has ended and says what it couldn't
 * verify. Then the server turns honest, and both sides come to where they would have been.
 */
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import {
  arrange, at, endOf, expectLockFree, expectNoSecretOut, expectNothingLost, expectOnlyWrittenSent, leaveHostileVault, look, MARK, SEARCH_THERE, VERSION_THERE,
  type HostileVault, type Name,
} from '../../test/hostileVault';
import type { WireItem } from '../../test/sealedAcceptance';
import { DAY, ID, noteBody, NOW, sealed, sealedDeletion, synced, token, versionBody, searchBody } from '../../test/sealedVault';
import { getConflictInfo } from './conflictService';
import { getDB, STORES } from './db';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { fetchAgain, fetchFileAgain } from './sealedRepair';
import type { SealedOutcome } from './sealedRun';
import { syncSealed } from './sealedSync';
import { syncRepository } from './syncRepository';

afterEach(async () => {
  await leaveHostileVault();
  vi.restoreAllMocks();
});

type Json = Record<string, unknown>;
type Page = { items: WireItem[]; nextCursor: string; hasMore: boolean; remaining: number };
type Answer = { accepted: Json[]; rejected: Json[]; skipped: Json[]; missingBlobs: string[] };

const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const route = {
  vault: ({ path }: FakeRequest) => path === '/api/v2/vault',
  push: ({ path }: FakeRequest) => path === '/api/v2/sync/push',
  pull: ({ path }: FakeRequest) => path === '/api/v2/sync/pull',
  item: ({ path }: FakeRequest) => path.startsWith('/api/v2/items/'),
  getFile: ({ method, path }: FakeRequest) => method === 'GET' && path.startsWith('/api/v2/blobs/'),
  putFile: ({ method }: FakeRequest) => method === 'PUT',
};
type Route = keyof typeof route;
const itemsOf = ({ body }: FakeRequest) => (body as { items: WireItem[] }).items;
const nameOf = ({ kind, id }: { kind: string; id: string }) => `${kind} ${id}`;

/** Have the server do as it should, and then change what it says */
function changing<Reply = Json>({ server }: HostileVault, which: Route, change: (reply: Reply, request: FakeRequest) => unknown): void {
  server.after = async (request, response) => route[which](request) ? json(await change(await response.json() as Reply, request)) : undefined;
}
const changingPages = (vault: HostileVault, change: (items: WireItem[], page: Page) => WireItem[] | Promise<WireItem[]>) =>
  changing<Page>(vault, 'pull', async page => ({ ...page, items: await change(page.items, page) }));
/** Have it answer without doing anything */
function answering({ server }: HostileVault, which: Route, answer: (request: FakeRequest) => Response | undefined | Promise<Response | undefined>): void {
  server.before = async request => route[which](request) ? answer(request) : undefined;
}
const only = <Name extends Partial<{ kind: string; id: string }>>(name: Name, change: (item: WireItem) => object) => (items: WireItem[]) =>
  items.map(item => item.id === name.id && (!name.kind || item.kind === name.kind) ? { ...item, ...change(item) } as WireItem : item);

/** When both sides are again what they would have been with an honest server, at the latest */
type Mends =
  | 'by itself' // within two syncs
  | 'fetched again' // once the person asks for it in vault health, where it is listed
  | 'in the monthly pull' // when everything is pulled again. Until then nobody can tell
  | 'edited' // for what was accepted and dropped: not before it is changed again
  | 'not the same' // the person has more to settle than there would have been. `then` checks it
  | 'not by itself'; // the server has named a generation that it is behind from then on. The person is asked what to do

interface Case {
  turn: (vault: HostileVault) => unknown;
  /** Each as `kind name reason`, sorted */
  unverified?: (vault: HostileVault) => string[];
  stopped?: SealedOutcome['stopped'];
  says?: Partial<SealedOutcome>;
  /** Notes whose text may be in their history instead */
  replaced?: Name[];
  mends?: Mends;
  /** What the server still lacks in the end, though this device can't know */
  lacks?: (vault: HostileVault) => string[];
  then?: (vault: HostileVault) => Promise<void>;
}

const unverifiedOf = ({ unverified }: Pick<SealedOutcome, 'unverified'>) => unverified.map(({ kind, id, reason }) => `${kind} ${id} ${reason}`).sort();
const fileOf = ({ ids }: HostileVault) => ids.awaitedFile;
const theirs = (vault: HostileVault, name: Name) => vault.server.held(vault.account, 'note', at(name))!;

/** What both sides have in the end, with an honest server */
type End = Awaited<ReturnType<typeof endOf>>;
let honestEnd: End;
beforeAll(async () => {
  const vault = await arrange();
  const outcome = await synced(vault);
  expect(unverifiedOf(outcome)).toEqual([]);
  expect(outcome).toMatchObject({ heldBack: [], lostByServer: [], conflictNoteIds: [], heldDeletions: 0, nameless: 0 });
  await expectNothingLost(vault);
  await expectOnlyWrittenSent(vault, vault.server.requests);
  await expectNoSecretOut(vault, outcome);
  await synced(vault);
  honestEnd = await endOf(vault);
  expect(outcome.arrivedFiles).toEqual([fileOf(vault)]);
  await leaveHostileVault();
  vi.restoreAllMocks();
}, 30_000);

async function mend(how: Mends, vault: HostileVault): Promise<void> {
  if (how === 'fetched again') {
    for (const { kind, id } of await syncRepository.getUnverified()) await (kind === 'file' ? fetchFileAgain(id) : fetchAgain(kind, id));
  }
  if (how === 'in the monthly pull' || how === 'edited') vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
  if (how === 'edited') {
    // Taking the change back at once leaves everything as it was, but for the revision
    for (const [id, { pinned }] of (await look()).notes) {
      const isWaiting = [at('conflict'), at('held')].includes(id);
      if (!isWaiting) for (const _ of [pinned, !pinned]) await noteService.togglePin(id);
    }
    await savedSearches.update(vault.ids.search, { query: 'other' });
    await savedSearches.update(vault.ids.search, { query: `query ${MARK}` });
  }
}

async function plays({ turn, unverified = () => [], stopped, says, replaced = [], mends = 'by itself', lacks = () => [], then }: Case): Promise<void> {
  const vault = await arrange();
  const { server } = vault;
  await turn(vault);
  const outcome = await syncSealed(vault.account);
  if (outcome.error) throw outcome.error;
  expect(outcome.stopped).toBe(stopped);
  expect(unverifiedOf(outcome)).toEqual(unverified(vault).sort());
  expect(outcome).toMatchObject({ lostByServer: [], conflictNoteIds: [], heldBack: [], heldDeletions: 0, nameless: 0, ...says });
  expect(server.requests.length).toBeLessThan(300);
  await expectLockFree();
  await expectNothingLost(vault, replaced);

  server.before = server.after = undefined;
  server.isBad = () => false;
  server.isFull = false;
  const honest = async () => {
    for (let n = 0; n < 2; n++) {
      if (mends === 'not by itself') expect((await syncSealed(vault.account)).stopped).toBe('lowerGeneration');
      else await synced(vault);
    }
    return endOf(vault);
  };
  let end = await honest();
  if (mends === 'not by itself') {
    await expectNothingLost(vault, replaced);
    await expectOnlyWrittenSent(vault, server.requests);
    return expectNoSecretOut(vault, outcome);
  }
  if (mends !== 'by itself' && mends !== 'not the same') {
    expect(end, 'it is mended sooner').not.toEqual(honestEnd);
    await mend(mends, vault);
    end = await honest();
  }
  await expectNothingLost(vault, replaced);
  await expectOnlyWrittenSent(vault, server.requests);
  await expectNoSecretOut(vault, outcome);
  await then?.(vault);
  if (mends === 'not the same') return;
  const missing = lacks(vault);
  // Versions have new keys in each run
  const isMissing = ({ kind, id, noteId }: End['server'][number]) => missing.includes(nameOf({ kind, id: noteId ?? id! }));
  expect(end).toEqual({ ...honestEnd, server: honestEnd.server.filter(item => !isMissing(item)) });
}

const cases = (all: Record<string, Case>) => it.each(Object.entries(all))('%s', (_name, each) => plays(each), 30_000);

describe('a server that sends back something other than it was given: it', () => {
  const spoilt = (kind: string, id: string) => `${kind} ${id} sealed`;
  const twoSwapped = (vault: HostileVault) => changingPages(vault, items => {
    const [one, two] = [theirs(vault, 'changedThere').data, theirs(vault, 'newThere').data];
    return only({ kind: 'note', id: at('newThere') }, () => ({ data: one }))(only({ id: at('changedThere') }, () => ({ data: two }))(items));
  });

  cases({
    'swaps the contents of two notes': {
      turn: twoSwapped, unverified: () => [spoilt('note', at('changedThere')), spoilt('note', at('newThere'))], mends: 'fetched again',
    },
    'gives a note under the id of another': {
      turn: vault => changingPages(vault, items => [...items, { ...theirs(vault, 'changedThere'), id: at('clean') }]),
      unverified: () => [spoilt('note', at('clean'))], mends: 'fetched again',
    },
    'gives a note as a revision that another note has': {
      turn: vault => changingPages(vault, only({ id: at('changedThere') }, () => ({ rev: theirs(vault, 'newThere').rev }))),
      unverified: () => [spoilt('note', at('changedThere'))], mends: 'fetched again',
    },
    'gives a note as a search with the same id': {
      turn: vault => changingPages(vault, items => [...items, { ...theirs(vault, 'changedThere'), kind: 'search' }]),
      unverified: () => [spoilt('search', at('changedThere'))], mends: 'fetched again',
    },
    'gives a version as a note, and a note as a version': {
      turn: vault => changingPages(vault, items => [
        ...items, { ...vault.server.held(vault.account, 'version', VERSION_THERE)!, kind: 'note', noteId: null },
        { ...theirs(vault, 'changedThere'), kind: 'version', noteId: at('clean') },
      ]),
      unverified: () => [spoilt('note', VERSION_THERE), spoilt('version', at('changedThere'))], mends: 'fetched again',
    },
    'gives a search as a note with the same id': {
      turn: vault => changingPages(vault, items => [...items, { ...vault.server.held(vault.account, 'search', SEARCH_THERE)!, kind: 'note' }]),
      unverified: () => [spoilt('note', SEARCH_THERE)], mends: 'fetched again',
    },
    'gives a note as a kind that nobody knows, and with fields that nobody knows': {
      turn: vault => changingPages(vault, items => [
        ...items, { ...theirs(vault, 'changedThere'), kind: 'folder' }, { ...theirs(vault, 'changedThere'), kind: 'folder', id: ID(990) }, { ...theirs(vault, 'newThere'), content: 'theirs', deleted: true } as WireItem,
      ]),
    },
    'gives entries that are no items': {
      turn: vault => changingPages(vault, items => [...items, null, 7, 'text', [], { kind: 'note', id: at('clean') }, { id: at('clean') }] as WireItem[]),
      unverified: () => [`note ${at('clean')} unreadable`], says: { nameless: 5 }, mends: 'fetched again',
    },
  });
});

describe('a server that goes back in time: it', () => {
  const replaying = (...which: (keyof HostileVault['old'])[]): Case['turn'] => vault => changingPages(vault, items => [...items, ...which.map(name => vault.old[name])]);
  cases({
    'gives an older state of a note that is in step': { turn: replaying('clean') },
    'gives an older state of one with an unsent edit, and of one that was put in the bin': { turn: replaying('edited', 'binned') },
    'gives an older state of one that waits in a conflict, and of one that is held in the bin': { turn: replaying('conflict', 'held') },
    'gives an older state of a search': { turn: replaying('search') },
    'gives a deletion that was undone since': { turn: replaying('undoneDeletion') },
    'gives everything twice, and then as it was': {
      turn: vault => changingPages(vault, items => [...items, ...items, ...Object.values(vault.old)]),
    },
    'gives only what is old, and says that is all': {
      turn: vault => changingPages(vault, () => Object.values(vault.old)), mends: 'in the monthly pull',
    },
  });
});

describe('a server that lies about what it can read: it', () => {
  const revs = (vault: HostileVault) => [theirs(vault, 'clean').rev, theirs(vault, 'edited').rev];
  cases({
    'says that a note follows others, or none': {
      turn: vault => changingPages(vault, items => only({ id: at('newThere') }, () => ({ ancestors: revs(vault) }))(only({ id: at('changedThere') }, () => ({ ancestors: [] }))(items))),
    },
    'says that notes are gone, and that a deletion isn\'t': {
      turn: vault => changingPages(vault, items => [...items.map(item => ({ ...item, gone: item.kind !== 'version' })), { ...vault.old.undoneDeletion, gone: false }]),
    },
    'says that a version is of another note': {
      turn: vault => changingPages(vault, only({ id: VERSION_THERE }, () => ({ noteId: at('clean') }))),
    },
    'says that notes name other files, or none': {
      turn: vault => changingPages(vault, items => only({ id: at('newThere') }, () => ({ blobs: [vault.ids.hereFile, ID(777)] }))(only({ id: at('awaiting') }, () => ({ blobs: [] }))(items))),
    },
  });
});

describe('a server that keeps things back: it', () => {
  cases({
    'leaves out a change': {
      turn: vault => changingPages(vault, items => items.filter(({ id }) => id !== at('changedThere'))), mends: 'in the monthly pull',
    },
    'says that there is nothing': { turn: vault => changingPages(vault, () => []), mends: 'in the monthly pull' },
    'says that it lacks a file': {
      turn: vault => answering(vault, 'getFile', () => json({}, 404)), mends: 'in the monthly pull',
    },
  });

  const accepting = (vault: HostileVault) => answering(vault, 'push', request => json({
    accepted: itemsOf(request).map(({ kind, id, rev }) => ({ kind, id, rev })), rejected: [], skipped: [], missingBlobs: [],
  }));
  cases({
    'says that it took what it dropped': {
      // A note that is new there is sent again only if it is changed. The state before a note's edit was "taken" too, and isn't sent with the next
      turn: accepting, mends: 'edited', lacks: () => [`version ${at('edited')}`],
    },
    'says that it has every file, and keeps none': {
      turn: vault => answering(vault, 'putFile', () => new Response(null, { status: 200 })),
    },
    'says that a note is there no more, though it is': {
      turn: ({ server }) => {
        let isAsked = false;
        server.before = async request => {
          if (route.item(request)) { isAsked = true; return json({}, 404); }
          return undefined;
        };
        server.after = async (request, response) => {
          if (!route.push(request) || isAsked) return undefined;
          const reply = await response.json() as Answer;
          const isVersion = ({ kind, id }: Json) => kind === 'version' && itemsOf(request).find(item => item.id === id)?.noteId === at('history');
          return json({ ...reply, accepted: reply.accepted.filter(item => !isVersion(item)), skipped: reply.accepted.filter(isVersion).map(({ kind, id }) => ({ kind, id })) });
        };
      },
    },
  });
});

describe('a server whose pull has no end or no sense: it', () => {
  const page = (change: (page: Page, request: FakeRequest, count: number) => object): Case['turn'] => vault => {
    let count = 0;
    changing<Page>(vault, 'pull', (reply, request) => ({ ...reply, ...change(reply, request, ++count) }));
  };
  const unreadable = (turn: Case['turn']): Case => ({ turn, stopped: 'unreadableReply' });
  cases({
    'gives the same page for ever': unreadable(page((_, { body }) => ({ hasMore: true, nextCursor: (body as { cursor: string }).cursor }))),
    'goes round in a circle': unreadable(page((_, __, count) => ({ hasMore: true, nextCursor: `c${count % 3}` }))),
    'says that there is more, and gives none': unreadable(page(() => ({ hasMore: true, items: [], nextCursor: 'next' }))),
    'says that there is more, and gives none under one new cursor after the other': unreadable(page((_, __, count) => {
      // Or the test would never end either
      if (count > 50) throw new Error('it was asked for ever');
      return { hasMore: true, items: [], nextCursor: `c${count}` };
    })),
    'gives more than it was asked for': unreadable(page(({ items }) => ({ items: Array.from({ length: 101 }, () => items[0]) }))),
    'gives a cursor that is none': unreadable(page(() => ({ nextCursor: '' }))),
    'gives a cursor without end': unreadable(page(() => ({ nextCursor: 'c'.repeat(2000) }))),
    'says that less than nothing is left': unreadable(page(() => ({ remaining: -1 }))),
    'says that more is left than there can be': unreadable(page(() => ({ remaining: 1e12 }))),
    'says that nothing is left, but that there is more': { turn: page((_, __, count) => ({ remaining: 0, hasMore: count === 1, nextCursor: `c${count}` })) },
    'says that much is left, but that there is no more': { turn: page(() => ({ remaining: 5000 })) },
    'says how many wait in the inbox in words': unreadable(page(() => ({ inboxCount: 'none' }))),
  });

  it('gives a page of the same under a new cursor for ever', async () => {
    const vault = await arrange();
    let count = 0;
    const filler = Array.from({ length: 100 }, () => ({ ...theirs(vault, 'changedThere'), kind: 'folder' }));
    changing<Page>(vault, 'pull', reply => ({ ...reply, items: ++count === 1 ? reply.items : filler, hasMore: true, nextCursor: `c${count}`, remaining: 10 }));
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', unverified: [] });
    expect(count).toBeLessThan(110);
    await expectLockFree();
    await expectNothingLost(vault);
    vault.server.after = undefined;
    for (let n = 0; n < 2; n++) await synced(vault);
    expect(await endOf(vault)).toEqual(honestEnd);
  }, 30_000);
});

describe('a server that answers a push with nonsense: it', () => {
  /** Only the push of notes, as there are others for the deletion and the search */
  const ofNotes = (change: (reply: Answer, items: WireItem[], vault: HostileVault) => object): Case['turn'] => vault =>
    changing<Answer>(vault, 'push', (reply, request) => itemsOf(request).some(({ kind, gone }) => kind === 'note' && !gone)
      ? { ...reply, ...change(reply, itemsOf(request), vault) } : reply);
  const nonsense = (turn: Case['turn']): Case => ({ turn, stopped: 'unreadableReply' });
  const refusal = (over: object = {}) => ({ kind: 'note', id: at('edited'), ...over });
  const withoutEdited = (all: Json[]) => all.filter(({ id }) => id !== at('edited'));

  cases({
    'says that it took a note that it wasn\'t sent': nonsense(ofNotes(({ accepted }, _, vault) => ({ accepted: [...accepted, { kind: 'note', id: at('clean'), rev: theirs(vault, 'clean').rev }] }))),
    'says twice that it took one': nonsense(ofNotes(({ accepted }) => ({ accepted: [...accepted, accepted[0]] }))),
    'says that it took one and refused it': nonsense(ofNotes(() => ({ rejected: [refusal()] }))),
    'says that it took another revision': nonsense(ofNotes(({ accepted }, _, vault) => ({ accepted: accepted.map(each => ({ ...each, rev: theirs(vault, 'clean').rev })) }))),
    'refuses a note that it wasn\'t sent': nonsense(ofNotes(() => ({ rejected: [{ kind: 'note', id: at('clean') }] }))),
    'says nothing of one': nonsense(ofNotes(({ accepted }) => ({ accepted: withoutEdited(accepted) }))),
    'says that it skipped a note, as if that was a version': nonsense(ofNotes(({ accepted }) => ({ accepted: withoutEdited(accepted), skipped: [{ kind: 'note', id: at('edited') }] }))),
    'lacks files without end': nonsense(ofNotes(() => ({ missingBlobs: Array.from({ length: 1001 }, (_, n) => ID(n)) }))),
    'lacks files that nothing names': { turn: ofNotes(() => ({ missingBlobs: Array.from({ length: 1000 }, (_, n) => ID(5000 + n)) })) },
    'lacks a file that it has, and that it wasn\'t sent the name of': { turn: ofNotes((_, __, { ids }) => ({ missingBlobs: [ids.hereFile] })) },

    'refuses a note without saying for what': {
      turn: ofNotes(({ accepted }) => ({ accepted: withoutEdited(accepted), rejected: [refusal()] })),
      unverified: () => [`note ${at('edited')} noHead`],
    },
    'refuses a note for its own older state': {
      turn: ofNotes(({ accepted }, _, vault) => ({ accepted: withoutEdited(accepted), rejected: [refusal({ head: vault.old.edited })] })),
      unverified: () => [`note ${at('edited')} contradiction`],
    },
    'refuses a note for the very state that it was sent': {
      turn: ofNotes(({ accepted }, items) => ({ accepted: withoutEdited(accepted), rejected: [refusal({ head: items.find(({ id }) => id === at('edited')) })] })),
      unverified: () => [`note ${at('edited')} contradiction`],
    },
    'refuses a note for another one': {
      turn: ofNotes(({ accepted }, _, vault) => ({ accepted: withoutEdited(accepted), rejected: [refusal({ head: theirs(vault, 'changedThere') })] })),
      unverified: () => [`note ${at('edited')} unreadable`],
    },
    'refuses a note for another one, under its id': {
      turn: ofNotes(({ accepted }, _, vault) => ({ accepted: withoutEdited(accepted), rejected: [refusal({ head: { ...theirs(vault, 'changedThere'), id: at('edited') } })] })),
      unverified: () => [`note ${at('edited')} sealed`],
    },
    'calls a note bad, by itself or with others': {
      turn: ({ server }) => { server.isBad = ({ id }) => id === at('edited'); }, says: { heldBack: [expect.objectContaining({ kind: 'note', id: at('edited') })] },
      mends: 'in the monthly pull', // Or on the day after, or once it is changed
    },
    'calls everything bad': {
      turn: ({ server }) => { server.before = async request => route.push(request) || route.putFile(request) ? json({}, 400) : undefined; }, stopped: 'unreadableReply',
    },
    'takes files, and calls everything else bad': {
      turn: vault => answering(vault, 'push', () => json({}, 400)), says: { heldBack: expect.any(Array) }, mends: 'in the monthly pull',
    },
    'calls everything too large': {
      turn: vault => answering(vault, 'push', () => json({}, 413)), says: { heldBack: expect.any(Array) }, mends: 'in the monthly pull',
    },
    'has no room for anything': { turn: ({ server }) => { server.isFull = true; }, stopped: 'overQuota', says: { heldBack: expect.any(Array) }, mends: 'in the monthly pull' },
  });

  it('gives a genuine version of another note as what both sides were built on', async () => {
    const vault = await arrange();
    const { server, account, keys, old } = vault;
    // A genuine change there, so that there is a conflict to give it with
    const base = (await getDB().get(STORES.NOTES, at('edited')))!.serverHash!;
    server.plant(account, await sealed(keys, noteBody({ id: at('edited'), content: `edited there ${MARK}`, tags: [], hashChain: [token('e'), base] })));
    vault.written.add(JSON.stringify({ ...vault.before.notes.get(at('edited')), content: `edited there ${MARK}`, tags: [] }));
    const other = server.held(account, 'version', VERSION_THERE)!;
    let given = 0;
    changing<Answer>(vault, 'push', reply => ({ ...reply, rejected: reply.rejected.map(each => ({ ...each, ancestor: { ...other, noteId: at(++given ? 'edited' : 'clean') } })) }));
    expect(await synced(vault)).toMatchObject({ conflictNoteIds: [at('edited')], unverified: [] });
    expect(given).toBe(1);
    const conflict = await getConflictInfo(at('edited'));
    expect(conflict).toMatchObject({ serverContent: `edited there ${MARK}` });
    expect(conflict?.ancestorContent).not.toContain('older there');
    await expectNothingLost(vault);
    await expectOnlyWrittenSent(vault, server.requests);
    expect(old.edited.id).toBe(at('edited'));
  }, 30_000);
});

describe('a server whose vault is another all of a sudden: it', () => {
  type Vault = { state: string; generation: number; keyId: string | null };
  const says = (change: Partial<Vault>, from = 1): Case['turn'] => vault => {
    let asked = 0;
    changing<Vault>(vault, 'vault', reply => ++asked < from ? reply
      : { ...reply, ...change, ...(change.state && { keyId: null, wrappedKey: null, keyUpdatedAt: null }) });
  };
  /** It refuses a request in the middle of the sync, and says that when it is asked why */
  const later = (which: Route, change: Partial<Vault>): Case['turn'] => vault => {
    says(change, 2)(vault);
    answering(vault, which, () => json({ code: 'vault_changed' }, 409));
  };
  const KEY = 'AAAAAAAAAAAAAAAAAAAAAA';
  const changes: [string, Partial<Vault>, SealedOutcome['stopped'], Mends?][] = [
    ['an older one', { generation: 0, state: 'empty' }, 'lowerGeneration'],
    ['a newer one', { generation: 2 }, 'needsKey', 'not by itself'],
    ['one with another key', { keyId: KEY }, 'needsKey'],
    ['empty', { state: 'empty' }, 'serverEmpty'],
    ['one from before sealed sync', { state: 'legacy' }, 'needsUpgrade'],
  ];
  cases(Object.fromEntries(changes.map(([name, change, stopped, mends]) => [`says that it is ${name}, at once`, { turn: says(change), stopped, mends }])));
  for (const which of ['push', 'pull', 'getFile', 'putFile'] as const) {
    cases(Object.fromEntries([...changes, ['the same as before', {}, 'moving'] as typeof changes[number]]
      .map(([name, change, stopped, mends]) => [`refuses a ${which}, and says that it is ${name}`, { turn: later(which, change), stopped, mends }])));
  }
  it('sends nothing at all to a vault that isn\'t the one it joined', async () => {
    const vault = await arrange();
    await says({ keyId: KEY })(vault);
    await syncSealed(vault.account);
    expect(vault.server.requests.map(({ path }) => path)).toEqual(['/api/v2/vault']);
  });
});

/** It says that it skipped a version of a note that is in step, so it is asked for the note */
const skipping = ({ server, ids }: HostileVault) => {
  server.after = async (request, response) => {
    if (!route.push(request)) return undefined;
    const reply = await response.json() as Answer;
    const isIt = ({ id }: Json) => id === ids.version;
    return json({ ...reply, accepted: reply.accepted.filter(each => !isIt(each)), skipped: reply.accepted.filter(isIt).map(({ kind, id }) => ({ kind, id })) });
  };
};

describe('a server that gives the answer to another request: it', () => {
  const REPLIES: Record<string, (vault: HostileVault) => unknown> = {
    'a pull\'s': vault => ({ items: [theirs(vault, 'changedThere')], nextCursor: 'c', hasMore: false, remaining: 0, inboxCount: 0 }),
    'a push\'s': () => ({ accepted: [], rejected: [], skipped: [], missingBlobs: [] }),
    'an item\'s': vault => theirs(vault, 'changedThere'),
    'the vault\'s': () => ({ state: 'ready', generation: 1, keyId: 'x', wrappedKey: 'opaque', keyUpdatedAt: 'then', move: null, sealedSync: true }),
    'nothing': () => null,
    'a file\'s': vault => vault.server.vaultOf(vault.account).blobs.get(vault.ids.hereFile)!,
  };
  const all: Record<string, Case> = {};
  for (const [name, reply] of Object.entries(REPLIES)) {
    const give = (which: Route): Case['turn'] => vault => answering(vault, which, () => {
      const value = reply(vault);
      return value instanceof Uint8Array ? new Response(value as BodyInit) : json(value);
    });
    all[`${name} to the vault's`] = { turn: give('vault'), stopped: 'unreadableReply' };
    if (name !== 'a push\'s') all[`${name} to a push`] = { turn: give('push'), stopped: 'unreadableReply' };
    if (name !== 'a pull\'s') all[`${name} to a pull`] = { turn: give('pull'), stopped: 'unreadableReply' };
    all[`${name} to an item's`] = { turn: vault => { skipping(vault); return give('item')(vault); }, stopped: 'unreadableReply', says: { hasPulled: true } };
    // Its status said enough. That it lacks the file, the next push tells
    all[`${name} to a file that is sent`] = { turn: give('putFile') };
    if (name !== 'a file\'s') all[`${name} to a file's`] = {
      turn: give('getFile'), unverified: vault => [`file ${fileOf(vault)} ${name === 'nothing' ? 'unreadable_reply' : 'sealed'}`], mends: 'fetched again',
    };
  }
  cases(all);
});

describe('a server that gives a wrong file: it', () => {
  const giving = (make: (vault: HostileVault, genuine: Uint8Array) => Uint8Array): Case['turn'] => vault =>
    answering(vault, 'getFile', () => new Response(make(vault, vault.server.vaultOf(vault.account).blobs.get(fileOf(vault))!) as BodyInit));
  const wrong = (turn: Case['turn'], reason = 'sealed'): Case => ({ turn, unverified: vault => [`file ${fileOf(vault)} ${reason}`], mends: 'fetched again' });
  cases({
    'gives another file': wrong(giving(({ server, account, ids }) => server.vaultOf(account).blobs.get(ids.hereFile)!)),
    'gives an item in its place': wrong(giving(vault => Uint8Array.from(atob(theirs(vault, 'clean').data), char => char.charCodeAt(0)))),
    'gives only the start of it': wrong(giving((_, genuine) => genuine.slice(0, -1))),
    'gives more than there is': wrong(giving((_, genuine) => new Uint8Array([...genuine, 0]))),
    'gives an empty one': wrong(giving(() => new Uint8Array()), 'unreadable_reply'),
  });
});

describe('a server whose reply is huge or has no end', () => {
  const MB = 1024 * 1024;
  /** Spaces before a text that would do, so that only the size is wrong */
  const endless = () => {
    let given = 0;
    let isCut = false;
    const chunk = new Uint8Array(MB).fill(0x20);
    const body = new ReadableStream<Uint8Array>({
      pull: controller => { given++; controller.enqueue(chunk); },
      cancel: () => { isCut = true; },
    });
    return { reply: () => new Response(body), given: () => given, isCut: () => isCut };
  };
  it.each<[Route, number, SealedOutcome['stopped'], true | undefined]>([
    ['vault', 1, 'replyTooLarge', undefined],
    ['push', 64, 'replyTooLarge', true],
    ['pull', 64, 'replyTooLarge', undefined],
    ['item', 64, 'replyTooLarge', true],
    ['putFile', 1, undefined, true], // Its status said enough. That it lacks the file, the next push tells
    ['getFile', 100, undefined, true],
  ])('to a %s request is cut off, and nothing is lost', async (which, most, stopped, hasPulled) => {
    const vault = await arrange();
    if (which === 'item') skipping(vault);
    const { reply, given, isCut } = endless();
    let asked = 0;
    answering(vault, which, () => asked++ === 0 ? reply() : json({}, 500));
    const outcome = await syncSealed(vault.account);
    expect([outcome.stopped, outcome.hasPulled]).toEqual([stopped, hasPulled]);
    expect(unverifiedOf(outcome)).toEqual(which === 'getFile' ? [`file ${fileOf(vault)} reply_too_large`] : []);
    expect(asked).toBeGreaterThan(0);
    expect(isCut()).toBe(true);
    expect(given()).toBeLessThanOrEqual(most + 3);
    await expectLockFree();
    await expectNothingLost(vault);
    vault.server.before = vault.server.after = undefined;
    if (which === 'getFile') await fetchFileAgain(fileOf(vault));
    for (let n = 0; n < 2; n++) await synced(vault);
    expect(await endOf(vault)).toEqual(honestEnd);
    await expectOnlyWrittenSent(vault, vault.server.requests);
  }, 30_000);
});

describe('a byte that the server changed', () => {
  /** Every byte of the version, the nonce and the tag, and of the rest at least one in nine */
  const spoiltAll = (bytes: Uint8Array): Uint8Array[] => [...bytes.keys()]
    .filter(at => at < 13 || at >= bytes.length - 16 || at % 9 === 0)
    .map(at => bytes.map((byte, index) => index === at ? byte ^ (1 << at % 8) : byte));

  it('leaves no note, version, search or deletion that opens', async () => {
    const vault = await arrange();
    const { server, account, keys } = vault;
    await synced(vault);
    const before = await look();
    const chain = (await getDB().get(STORES.NOTES, at('clean')))!.hashChain as string[];
    // Each would change something, if it was taken
    const genuine = [
      await sealed(keys, noteBody({ id: at('clean'), content: `taken ${MARK}`, hashChain: [token('taken'), ...chain] })),
      await sealed(keys, versionBody({ versionKey: ID(300), noteId: at('clean'), content: `taken ${MARK}` })),
      await sealed(keys, searchBody({ id: SEARCH_THERE, name: `taken ${MARK}`, hashChain: [token('taken'), token('their search')] })),
      await sealedDeletion(keys, at('changedThere'), [token('taken'), token('t')]),
    ];
    const bad = genuine.flatMap(item => spoiltAll(Uint8Array.from(atob(item.data), char => char.charCodeAt(0)))
      .map(bytes => ({ ...item, data: btoa(String.fromCharCode(...bytes)) })));
    expect(bad.length).toBeGreaterThan(4 * 29);
    const pages = Math.ceil(bad.length / 100);
    let count = 0;
    changing<Page>(vault, 'pull', reply => ({ ...reply, items: bad.slice(count * 100, ++count * 100), nextCursor: `v2.1.${count}`, hasMore: count < pages, remaining: 0 }));
    const outcome = await synced(vault);
    expect(count).toBe(pages);
    expect(unverifiedOf(outcome)).toEqual(genuine.map(({ kind, id }) => `${kind} ${id} sealed`).sort());
    expect(await look()).toEqual(before);

    // The very same as they were
    vault.server.after = undefined;
    for (const item of genuine) server.plant(account, item);
    expect(unverifiedOf(await synced(vault))).toEqual([]);
    const after = await look();
    expect(after.notes.get(at('clean'))?.content).toBe(`taken ${MARK}`);
    expect(after.versions.get(ID(300))?.content).toBe(`taken ${MARK}`);
    expect(after.searches.get(SEARCH_THERE)?.name).toBe(`taken ${MARK}`);
    expect(after.notes.has(at('changedThere'))).toBe(false);
  }, 30_000);

  it('leaves no file that opens', async () => {
    const vault = await arrange();
    const id = fileOf(vault);
    const genuine = vault.server.vaultOf(vault.account).blobs.get(id)!;
    answering(vault, 'getFile', () => json({}, 404));
    await synced(vault);
    const all = spoiltAll(genuine);
    expect(all.length).toBeGreaterThan(29);
    for (const bytes of all) {
      answering(vault, 'getFile', () => new Response(bytes as BodyInit));
      expect(await fetchFileAgain(id)).toBe('failed');
      expect(await getDB().getKey(STORES.ATTACHMENTS, id)).toBeUndefined();
    }
    vault.server.before = undefined;
    expect(await fetchFileAgain(id)).toBe('repaired');
    expect((await look()).files.get(id)).toBe(`bytes awaited ${MARK}`);
  }, 30_000);
});

describe('10,000 deletions', () => {
  const ELSEWHERE = 10_000;
  /** All that there are, a hundred at a time, whatever cursor it is asked with */
  const inPages = (vault: HostileVault, all: WireItem[]) => {
    let from = 0;
    changing<Page>(vault, 'pull', reply => {
      const items = all.slice(from, from += 100);
      return { ...reply, items, nextCursor: `v2.1.${from}`, hasMore: from < all.length, remaining: Math.max(all.length - from, 0) };
    });
  };

  it('made of one that is genuine delete nothing', async () => {
    const vault = await arrange();
    const ids = [...vault.before.notes.keys(), ...Array.from({ length: ELSEWHERE }, (_, n) => ID(10_000 + n))].filter(id => id !== at('undone'));
    inPages(vault, ids.map(id => ({ ...vault.old.undoneDeletion, id })));
    const outcome = await syncSealed(vault.account);
    expect(outcome.stopped).toBeUndefined();
    expect(outcome).toMatchObject({ heldDeletions: 0, lostByServer: [] });
    expect(outcome.unverified).toHaveLength(1000);
    expect(outcome.unverifiedMore).toBe(ids.length - 1000);
    await expectNothingLost(vault);
    await expectLockFree();
    vault.server.after = undefined;
    await mend('in the monthly pull', vault);
    for (let n = 0; n < 2; n++) await synced(vault);
    expect(await endOf(vault)).toEqual(honestEnd);
  }, 30_000);

  it('that a lost device made put every note in the bin, where the person finds them, and an unsent edit stays', async () => {
    const vault = await arrange();
    const { keys, before } = vault;
    const live = [...before.notes.values()].filter(({ deleted }) => !deleted).map(({ id }) => id);
    for (let n = 0; n < 8; n++) live.push((await noteService.createNote(`one more ${n} ${MARK}`)).id);
    vault.server.after = async request => route.pull(request) ? json({}, 500) : undefined;
    await syncSealed(vault.account); // All is there now
    const all: WireItem[] = [];
    for (const id of live) {
      const { hashChain } = (await getDB().get(STORES.NOTES, id))!;
      all.push(await sealedDeletion(keys, id, [token(`gone ${id.slice(-8)}`), ...hashChain as string[]]));
    }
    await noteService.updateNote(at('clean'), { content: `kept ${MARK}` });
    for (let n = 0; n < ELSEWHERE; n++) all.push(await sealedDeletion(keys, ID(10_000 + n), [token(`gone ${n}`)]));
    inPages(vault, all);
    answering(vault, 'push', () => json({}, 500));
    const outcome = await syncSealed(vault.account);
    const now = await look();
    for (const id of live) expect(now.notes.has(id), id).toBe(true);
    expect(now.notes.get(at('clean'))).toMatchObject({ content: `kept ${MARK}`, deleted: false });
    expect(outcome.heldDeletions).toBeGreaterThan(10);
    expect(outcome.unverified).toEqual([]);
    expect([...now.files.values()]).toEqual(expect.arrayContaining([...before.files.values()]));
    await expectLockFree();
  }, 30_000);
});

it('a server that echoes what it is sent, in errors too, gets no text into a message, a log or a record', async () => {
  const vault = await arrange();
  vault.server.before = async request => route.vault(request) ? undefined
    : new Response(JSON.stringify({ error: `no: ${JSON.stringify(request.body)}`, code: MARK }), { status: 500, statusText: 'x' });
  const outcome = await syncSealed(vault.account);
  expect(outcome.stopped).toBe('serverError');
  await expectNoSecretOut(vault, outcome);
  await expectNothingLost(vault);
}, 30_000);
