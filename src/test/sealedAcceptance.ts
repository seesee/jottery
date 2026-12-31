/**
 * What a server of version 2 answers (docs/sync-protocol.md, "How a push is judged" and what
 * goes with it), as cases that run against any server. sealedServer.test.ts runs them against
 * the one that the client's tests use, and a script outside the suite against the real one, so
 * that the two can't come to differ.
 */
import { expect } from 'vitest';
import { newToken } from '../lib/services/sealedFormat';
import { arrayBufferToBase64 } from '../lib/utils/base64';

export interface WireItem {
  kind: string;
  id: string;
  noteId: string | null;
  rev: string;
  ancestors: string[];
  blobs: string[];
  gone: boolean;
  data: string;
}

/** An account with a vault, and a device's key for it */
export interface TestAccount {
  endpoint: string;
  apiKey: string;
  generation: number;
  keyId: string;
}

type Name = [kind: string, id: string];
interface PushReply {
  accepted: { kind: string; id: string; rev: string }[];
  rejected: { kind: string; id: string; head?: WireItem; ancestor?: WireItem }[];
  skipped: { kind: string; id: string }[];
  missingBlobs: string[];
}
interface VaultReply { state: string; generation: number; keyId: string | null; wrappedKey: string | null; keyUpdatedAt: string | null; move: object | null; sealedSync: boolean }
interface PageReply { items: WireItem[]; nextCursor: string; hasMore: boolean; remaining: number; inboxCount: number }

const rev = newToken;
const uuid = () => crypto.randomUUID();
const bytes = (length: number) => arrayBufferToBase64(new Uint8Array(length));

export function wireItem(over: Partial<WireItem> = {}): WireItem {
  return { kind: 'note', id: uuid(), noteId: null, rev: rev(), ancestors: [], blobs: [], gone: false, data: bytes(29), ...over };
}
const versionOf = (note: WireItem, over: Partial<WireItem> = {}) => wireItem({ kind: 'version', noteId: note.id, rev: note.rev, ...over });
/** The same item after a change */
const next = (item: WireItem, over: Partial<WireItem> = {}): WireItem => ({ ...item, rev: rev(), ancestors: [item.rev, ...item.ancestors], ...over });

/** Requests as they are, with nothing of the client in between */
export function device({ endpoint, apiKey, generation, keyId }: TestAccount) {
  const ask = async (method: string, path: string, body?: unknown, headers: Record<string, string> = {}) => {
    const isFile = body instanceof Uint8Array;
    const response = await fetch(`${endpoint}${path}`, {
      method,
      headers: { Authorization: `Bearer ${apiKey}`, 'Content-Type': isFile ? 'application/octet-stream' : 'application/json', ...headers },
      body: (isFile || body === undefined ? body : JSON.stringify(body)) as BodyInit | undefined,
    });
    return { status: response.status, bytes: new Uint8Array(await response.arrayBuffer()) };
  };
  const json = <T>({ bytes }: { bytes: Uint8Array }) => JSON.parse(new TextDecoder().decode(bytes)) as T;
  const query = `?generation=${generation}&keyId=${keyId}`;

  const self = {
    ask,
    pushing: (items: unknown[], vault: object = {}) => ask('POST', '/api/v2/sync/push', { generation, keyId, items, ...vault }),
    async push(...items: WireItem[]): Promise<PushReply> {
      const reply = await self.pushing(items);
      expect(reply.status).toBe(200);
      return json(reply);
    },
    async page(cursor = '', limit?: number): Promise<PageReply> {
      const reply = await ask('POST', '/api/v2/sync/pull', { generation, keyId, cursor, limit });
      expect(reply.status).toBe(200);
      return json(reply);
    },
    async all(limit?: number): Promise<WireItem[]> {
      const items: WireItem[] = [];
      for (let page = await self.page('', limit); ; page = await self.page(page.nextCursor, limit)) {
        items.push(...page.items);
        if (!page.hasMore) return items;
      }
    },
    async item(kind: string, id: string): Promise<WireItem | null> {
      const reply = await ask('GET', `/api/v2/items/${kind}/${encodeURIComponent(id)}${query}`);
      return reply.status === 404 ? null : json(reply);
    },
    put: async (id: string, data = new Uint8Array(29)) => (await ask('PUT', `/api/v2/blobs/${encodeURIComponent(id)}${query}`, data)).status,
    get: (id: string) => ask('GET', `/api/v2/blobs/${encodeURIComponent(id)}${query}`),
    vault: async () => json<VaultReply>(await ask('GET', '/api/v2/vault')),
    /** The wrapped key of generation 1, unless the test says otherwise */
    puttingKey: (over: object, ifMatch?: string) =>
      ask('PUT', '/api/v2/vault/key', { generation: 1, keyId, wrappedKey: 'opaque', ...over }, ifMatch === undefined ? {} : { 'If-Match': ifMatch }),
    async putKey(over: object, ifMatch?: string): Promise<{ generation: number; keyUpdatedAt: string }> {
      const reply = await self.puttingKey(over, ifMatch);
      expect(reply.status).toBe(200);
      return json(reply);
    },
    code: async (reply: Promise<{ status: number; bytes: Uint8Array }>) => {
      const { status, bytes } = await reply;
      return [status, json<{ code?: string }>({ bytes }).code];
    },
  };
  return self;
}
export type TestDevice = ReturnType<typeof device>;

const names = (items: { kind: string; id: string }[]): Name[] => items.map(({ kind, id }) => [kind, id]);
const sorted = (list: Name[]) => [...list].sort((a, b) => a.join().localeCompare(b.join()));
const isAccepted = (reply: PushReply, ...items: WireItem[]) => {
  expect(reply).toMatchObject({ rejected: [], skipped: [] });
  expect(reply.accepted.map(({ kind, id, rev }) => `${kind} ${id} ${rev}`).sort())
    .toEqual(items.map(({ kind, id, rev }) => `${kind} ${id} ${rev}`).sort());
};

export const ACCEPTANCE_CASES: Record<string, (server: TestDevice) => Promise<void>> = {
  'takes what it has none of, a deletion too': async server => {
    const items = [wireItem(), wireItem({ kind: 'search' }), wireItem({ gone: true }), wireItem({ kind: 'later' })];
    isAccepted(await server.push(...items), ...items);
    expect(await server.all()).toEqual(items);
  },

  'takes the same revision again, which changes nothing': async server => {
    const items = [wireItem(), wireItem({ kind: 'search' }), wireItem({ gone: true })];
    const version = versionOf(items[0]);
    await server.push(...items, version);
    const { nextCursor } = await server.page();
    // Whatever else it says, as a revision is one state
    const again = [...items, version].map(item => ({ ...item, data: bytes(40), ancestors: [rev()] }));
    isAccepted(await server.push(...again), ...items, version);
    expect((await server.page(nextCursor)).items).toEqual([]);
    expect(await server.item('note', items[0].id)).toEqual(items[0]);
  },

  'takes what is built on its copy, however far back, and moves it to the end': async server => {
    const [first, other] = [wireItem(), wireItem()];
    await server.push(first, other);
    const edited = next(first, { ancestors: [rev(), rev(), first.rev] });
    isAccepted(await server.push(edited), edited);
    expect(await server.all()).toEqual([other, edited]);
  },

  'rejects anything else with its copy, for every kind': async server => {
    for (const over of [{}, { kind: 'search' }, { gone: true }]) {
      const held = wireItem(over);
      await server.push(held);
      const pushed = wireItem({ ...over, gone: false, id: held.id, ancestors: [rev()] });
      const reply = await server.push(pushed);
      expect(reply).toMatchObject({ accepted: [], skipped: [], missingBlobs: [] });
      expect(reply.rejected).toEqual([{ kind: held.kind, id: held.id, head: held }]);
      expect(await server.item(held.kind, held.id)).toEqual(held);
    }
  },

  'takes an edit built on a deletion, and rejects a deletion that isn\'t built on its copy': async server => {
    const note = wireItem();
    await server.push(note);
    expect((await server.push(wireItem({ id: note.id, gone: true }))).rejected).toMatchObject([{ head: note }]);
    const gone = next(note, { gone: true });
    isAccepted(await server.push(gone), gone);
    const back = next(gone, { gone: false });
    isAccepted(await server.push(back), back);
    expect(await server.all()).toEqual([back]);
  },

  'drops the versions of a deleted note, and tells of them no more': async server => {
    const [note, other] = [wireItem(), wireItem()];
    const [mine, another] = [versionOf(note), versionOf(other)];
    await server.push(note, other, mine, another);
    await server.push(next(note, { gone: true }));
    expect(await server.item('version', mine.id)).toBeNull();
    expect(sorted(names(await server.all()))).toEqual(sorted(names([note, other, another])));
    // Even once it is back, until a device sends them again
    const gone = (await server.item('note', note.id))!;
    await server.push(next(gone, { gone: false }));
    expect(await server.item('version', mine.id)).toBeNull();
    isAccepted(await server.push(mine), mine);
  },

  'keeps a version that it has, and says which': async server => {
    const note = wireItem();
    const held = versionOf(note);
    await server.push(note, held);
    const other = versionOf(note, { id: held.id, rev: rev() });
    expect((await server.push(other)).accepted).toEqual([{ kind: 'version', id: held.id, rev: held.rev }]);
    expect(await server.item('version', held.id)).toEqual(held);
  },

  'takes a version with its note in any order, and with one that it rejects': async server => {
    const note = wireItem();
    const first = versionOf(note);
    isAccepted(await server.push(first, note), first, note);
    const second = versionOf(note);
    const reply = await server.push(second, wireItem({ id: note.id }));
    expect(names(reply.accepted)).toEqual([['version', second.id]]);
    expect(names(reply.rejected)).toEqual([['note', note.id]]);
  },

  'skips a version whose note it lacks, or has as deleted': async server => {
    const gone = wireItem({ gone: true });
    await server.push(gone);
    const versions = [versionOf(wireItem()), versionOf(gone)];
    const reply = await server.push(...versions);
    expect(sorted(names(reply.skipped))).toEqual(sorted(names(versions)));
    expect(reply).toMatchObject({ accepted: [], rejected: [] });
  },

  'gives the newest version that both sides have in their history': async server => {
    const base = wireItem();
    const shared = next(base);
    const theirs = next(shared);
    const versions = [versionOf(base), versionOf(shared), versionOf(theirs)];
    await server.push(theirs, ...versions);
    const [rejected] = (await server.push(next(shared))).rejected;
    expect(rejected).toEqual({ kind: 'note', id: base.id, head: theirs, ancestor: versions[1] });
    // One that came with the push counts, and one that only the pushed side has doesn't
    const mine = next(base);
    expect((await server.push(mine, versionOf(mine))).rejected[0].ancestor).toEqual(versions[0]);
  },

  'names the files it lacks of what it took, and only of that': async server => {
    const files = [uuid(), uuid(), uuid()].sort();
    expect(await server.put(files[1])).toBe(201);
    const note = wireItem({ blobs: [files[2], files[1], files[0], files[2]] });
    expect((await server.push(note, wireItem({ gone: true, blobs: [uuid()] }))).missingBlobs).toEqual([files[0], files[2]]);
    expect((await server.item('note', note.id))!.blobs).toEqual(files);
    // Again, for one that it held already
    expect((await server.push(note)).missingBlobs).toEqual([files[0], files[2]]);
    expect((await server.push(wireItem({ id: note.id, blobs: [uuid()] }))).missingBlobs).toEqual([]);
  },

  'names a thousand files at most': async server => {
    const blobs = Array.from({ length: 1001 }, uuid).sort();
    expect((await server.push(wireItem({ blobs }))).missingBlobs).toEqual(blobs.slice(0, 1000));
  },

  'keeps the first file of an id': async server => {
    const id = uuid();
    const data = new Uint8Array(30).fill(7);
    expect((await server.get(id)).status).toBe(404);
    expect(await server.put(id, data)).toBe(201);
    expect(await server.put(id, new Uint8Array(29))).toBe(200);
    expect((await server.get(id)).bytes).toEqual(data);
    expect(await server.put(uuid(), new Uint8Array(28))).toBe(400);
  },

  'sends the items that name a late file again': async server => {
    const file = uuid();
    const [note, other] = [wireItem({ blobs: [file] }), wireItem()];
    const version = versionOf(note, { blobs: [file] });
    await server.push(note, version, other);
    const { nextCursor } = await server.page();
    await server.put(file);
    expect(sorted(names((await server.page(nextCursor)).items))).toEqual(sorted(names([note, version])));
    const after = await server.page((await server.page(nextCursor)).nextCursor);
    await server.put(file);
    expect((await server.page(after.nextCursor)).items).toEqual([]);
  },

  'pages in the order things came, and starts afresh from a cursor it can\'t use': async server => {
    const items = Array.from({ length: 5 }, () => wireItem());
    for (const item of items) await server.push(item);
    const first = await server.page('', 2);
    expect(first).toMatchObject({ items: items.slice(0, 2), hasMore: true, remaining: 3, inboxCount: 0 });
    const second = await server.page(first.nextCursor, 2);
    expect(second).toMatchObject({ items: items.slice(2, 4), hasMore: true, remaining: 1 });
    expect(await server.page(second.nextCursor, 2)).toMatchObject({ items: items.slice(4), hasMore: false, remaining: 0 });
    for (const cursor of ['nonsense', '17', 'v2.99.1', 'v2.1.999999']) {
      expect((await server.page(cursor, 2)).items).toEqual(items.slice(0, 2));
    }
  },

  'ends a page at 16 MiB, and leaves out the copies that would pass it': async server => {
    const large = Array.from({ length: 3 }, () => wireItem({ data: bytes(9 * 1024 * 1024) }));
    for (const item of large) await server.push(item);
    const page = await server.page();
    expect(names(page.items)).toEqual(names(large.slice(0, 1)));
    expect(page).toMatchObject({ hasMore: true, remaining: 2 });
    const { rejected } = await server.push(...large.map(({ id }) => wireItem({ id })));
    expect(rejected.map(({ head }) => !!head).sort()).toEqual([false, false, true]);
    const alone = rejected.find(({ head }) => !head)!;
    expect((await server.push(wireItem({ id: alone.id }))).rejected[0].head?.id).toBe(alone.id);
  },

  'refuses what breaks a rule, and stores none of the request': async server => {
    const good = wireItem();
    const bad: Partial<WireItem>[] = [
      { kind: 'Note' }, { kind: '' }, { id: '' }, { id: 'a\nb' }, { id: 'a'.repeat(201) }, { rev: 'short' }, { ancestors: ['short'] },
      { blobs: [''] }, { data: bytes(28) }, { data: '!' }, { kind: 'version' }, { kind: 'version', noteId: good.id, gone: true },
    ];
    for (const over of bad) expect((await server.pushing([good, wireItem(over)])).status, JSON.stringify(over)).toBe(400);
    expect((await server.pushing([good, good])).status).toBe(400);
    expect((await server.pushing(Array.from({ length: 1001 }, () => wireItem()))).status).toBe(413);
    // Five MiB for a request, but one item always goes
    const large = Array.from({ length: 2 }, () => wireItem({ data: bytes(3 * 1024 * 1024) }));
    expect((await server.pushing(large)).status).toBe(413);
    expect(await server.all()).toEqual([]);
    const huge = wireItem({ data: bytes(6 * 1024 * 1024) });
    isAccepted(await server.push(huge), huge);
    expect(await server.put(uuid(), new Uint8Array(5 * 1024 * 1024 + 1))).toBe(413);
  },

  'refuses another generation or key': async server => {
    for (const vault of [{ generation: 2 }, { keyId: 'A'.repeat(22) }]) {
      expect(await server.code(server.pushing([wireItem()], vault))).toEqual([409, 'vault_changed']);
      const query = new URLSearchParams({ generation: '1', keyId: 'B'.repeat(22), ...vault } as Record<string, string>);
      expect(await server.code(server.ask('GET', `/api/v2/items/note/x?${query}`))).toEqual([409, 'vault_changed']);
      expect(await server.code(server.ask('PUT', `/api/v2/blobs/x?${query}`, new Uint8Array(29)))).toEqual([409, 'vault_changed']);
    }
  },
};

/** What the cases of the wrapped key need: accounts that aren't ready yet, or not any more */
export interface KeyLab {
  /** A new account, with no key */
  account(): Promise<TestDevice>;
  /** The same, of a server that lets no account in */
  accountWhereOff(): Promise<TestDevice>;
  /** Give it something of version 1 */
  makeLegacy(device: TestDevice): Promise<void>;
  /** Delete the server's notes, as the person can */
  empty(device: TestDevice): Promise<void>;
}

const EMPTY = { state: 'empty', keyId: null, wrappedKey: null, keyUpdatedAt: null, move: null, sealedSync: true };
const OTHER_ID = 'AAAAAAAAAAAAAAAAAAAAAA';

export const KEY_CASES: Record<string, (lab: KeyLab) => Promise<void>> = {
  'takes the first key of an empty account, and gives it back as it was sent': async lab => {
    const mine = await lab.account();
    expect(await mine.vault()).toEqual({ ...EMPTY, generation: 0 });
    const wrappedKey = '{ "any":  "text é" }';
    const { generation, keyUpdatedAt } = await mine.putKey({ wrappedKey, replace: false });
    expect(generation).toBe(1);
    expect(await mine.vault()).toMatchObject({ state: 'ready', generation: 1, wrappedKey, keyUpdatedAt });
    expect(await mine.page()).toMatchObject({ items: [] });
  },

  'takes a first key only once, and says whether it was this one': async lab => {
    const mine = await lab.account();
    await mine.putKey({ replace: false });
    const before = await mine.vault();
    expect(await mine.code(mine.puttingKey({ replace: false }))).toEqual([409, 'key_changed']);
    expect(await mine.code(mine.puttingKey({ replace: false, keyId: OTHER_ID }))).toEqual([409, 'vault_changed']);
    expect(await mine.code(mine.puttingKey({ replace: false, generation: 2, keyId: OTHER_ID }))).toEqual([409, 'vault_changed']);
    expect(await mine.vault()).toEqual(before);
  },

  'lets the device choose the first generation, but none below the account\'s': async lab => {
    const mine = await lab.account();
    await mine.putKey({ replace: false, generation: 7 });
    await lab.empty(mine);
    expect(await mine.vault()).toEqual({ ...EMPTY, generation: 8 });
    expect(await mine.code(mine.puttingKey({ replace: false, generation: 7 }))).toEqual([409, 'vault_changed']);
    expect((await mine.putKey({ replace: false, generation: 8, keyId: OTHER_ID })).generation).toBe(8);
    expect(await mine.vault()).toMatchObject({ state: 'ready', generation: 8, keyId: OTHER_ID });
  },

  'takes none for an account of version 1': async lab => {
    const mine = await lab.account();
    await lab.makeLegacy(mine);
    expect(await mine.vault()).toEqual({ ...EMPTY, state: 'legacy', generation: 0 });
    expect(await mine.code(mine.puttingKey({ replace: false }))).toEqual([409, 'vault_changed']);
    expect(await mine.code(mine.puttingKey({ replace: true }))).toEqual([409, 'vault_changed']);
  },

  'takes none where sealed sync is off, but says what the account is': async lab => {
    const mine = await lab.accountWhereOff();
    expect(await mine.code(mine.puttingKey({ replace: false }))).toEqual([403, 'sealed_sync_off']);
    expect(await mine.vault()).toEqual({ ...EMPTY, generation: 0, sealedSync: false });
  },

  'replaces a wrapped key by the time that it was read, and no later one': async lab => {
    const mine = await lab.account();
    const first = await mine.putKey({ replace: false });
    const second = await mine.putKey({ wrappedKey: 'second' }, first.keyUpdatedAt);
    expect(second.keyUpdatedAt).not.toBe(first.keyUpdatedAt);
    expect(await mine.vault()).toMatchObject({ wrappedKey: 'second', keyUpdatedAt: second.keyUpdatedAt });
    // Whatever else is asked
    expect(await mine.code(mine.puttingKey({ wrappedKey: 'third', replace: true }, first.keyUpdatedAt))).toEqual([409, 'key_changed']);
    await mine.putKey({ wrappedKey: 'third' }, `"${second.keyUpdatedAt}"`);
    expect(await mine.vault()).toMatchObject({ wrappedKey: 'third' });
  },

  'replaces it whatever it was, but only under the same key and generation': async lab => {
    const mine = await lab.account();
    await mine.putKey({ replace: false });
    const { keyUpdatedAt } = await mine.putKey({ wrappedKey: 'second', replace: true });
    for (const over of [{ generation: 2 }, { keyId: OTHER_ID }]) {
      expect(await mine.code(mine.puttingKey({ ...over, replace: true }))).toEqual([409, 'vault_changed']);
      expect(await mine.code(mine.puttingKey(over, keyUpdatedAt))).toEqual([409, 'vault_changed']);
    }
    expect(await mine.vault()).toMatchObject({ generation: 1, wrappedKey: 'second', keyUpdatedAt });
  },

  'refuses what breaks a rule of the key': async lab => {
    const mine = await lab.account();
    for (const over of [{}, { generation: 0 }, { generation: 1.5 }, { keyId: 'short' }, { keyId: `${OTHER_ID.slice(1)}!` }, { wrappedKey: '' }]) {
      const condition = Object.keys(over).length > 0 && { replace: false };
      expect((await mine.puttingKey({ ...over, ...condition })).status, JSON.stringify(over)).toBe(400);
    }
    expect((await mine.puttingKey({ wrappedKey: 'x'.repeat(8193), replace: false })).status).toBe(413);
    expect((await mine.vault()).state).toBe('empty');
    await mine.putKey({ wrappedKey: 'x'.repeat(8192), replace: false });
  },
};
