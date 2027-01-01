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
    account: { endpoint, apiKey, generation, keyId },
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

// ---------------------------------------------------------------- Moving an account

/** What the cases of a move need. Each account has two devices */
export interface MoveLab {
  /** An account with a key, of generation 1 */
  ready(): Promise<[TestDevice, TestDevice]>;
  /** One that has synced nothing but with version 1, without a wrapped key */
  legacy(): Promise<[TestDevice, TestDevice]>;
  /** A ready one that may store so much, on a server that enforces quotas */
  withQuota(bytes: number): Promise<[TestDevice, TestDevice]>;
  /** A ready one on a server that lets no account move */
  whereOff(): Promise<[TestDevice, TestDevice]>;
  /** Delete the server's notes, as the person can */
  empty(device: TestDevice): Promise<void>;
  /** Delete the device, as the person can */
  revoke(device: TestDevice): Promise<void>;
  /** Nothing is heard of the move of an account for so long */
  beQuiet(device: TestDevice, minutes: number): Promise<void>;
}

interface Started { moveId: string; generation: number }
interface Contents extends Started { items: { kind: string; id: string; rev: string }[]; blobs: string[]; after: string | null }
const read = <T>({ bytes }: { bytes: Uint8Array }) => JSON.parse(new TextDecoder().decode(bytes)) as T;
const NEXT = '/api/v2/vault/next';
const NEW_KEY = { keyId: OTHER_ID, wrappedKey: 'new' };

/** The same device, once it knows that the account has another key */
const as = (mine: TestDevice, vault: { generation: number; keyId: string }) => device({ ...mine.account, ...vault });

/** The requests of a move, as a device sends them */
function mover(mine: TestDevice) {
  const self = {
    starting: (body: object | undefined = {}) => mine.ask('POST', NEXT, body),
    async start(body?: object): Promise<Started> {
      const reply = await self.starting(body);
      expect(reply.status).toBe(201);
      return read(reply);
    },
    listing: (after?: string) => mine.ask('GET', `${NEXT}${after === undefined ? '' : `?after=${encodeURIComponent(after)}`}`),
    async list(after?: string): Promise<Contents> {
      const reply = await self.listing(after);
      expect(reply.status).toBe(200);
      return read(reply);
    },
    putting: (moveId: string, ...items: unknown[]) => mine.ask('PUT', `${NEXT}/items`, { moveId, items }),
    async put(moveId: string, ...items: unknown[]): Promise<void> {
      const reply = await self.putting(moveId, ...items);
      expect([reply.status, reply.bytes.length]).toEqual([204, 0]);
    },
    putFile: async (moveId: string, id: string, data = new Uint8Array(29)) =>
      (await mine.ask('PUT', `${NEXT}/blobs/${encodeURIComponent(id)}?moveId=${moveId}`, data)).status,
    givingUp: (moveId: string) => mine.ask('DELETE', `${NEXT}?moveId=${moveId}`),
    /** What it would say if the device had read all there is */
    async commit(moveId: string, over: object = {}) {
      const contents = await self.listing();
      const { items = [], blobs = [] } = contents.status === 200 ? read<Partial<Contents>>(contents) : {};
      const { state, keyUpdatedAt } = await mine.vault();
      const readUpTo = state === 'ready' ? (await mine.page('', 500)).nextCursor : '';
      return mine.ask('POST', `${NEXT}/commit`, { moveId, ...NEW_KEY, keyUpdatedAt, items: items.length, blobs: blobs.length, readUpTo, ...over });
    },
  };
  return self;
}

const AT = '2026-11-01T10:00:00.000Z';
const oldContents = { createdAt: AT, modifiedAt: AT, content: 'sealed by version 1', tags: [], pinned: false, archived: false, deleted: false, version: 1 };
/** Something of every kind in an account of version 1, and its names */
async function fillOld(mine: TestDevice) {
  const [note, gone, search, file] = [uuid(), uuid(), uuid(), uuid()];
  const attachments = [{ id: file, filename: 'name', mimeType: 'text/plain', size: 5, data: file }];
  const version = { ...oldContents, versionKey: `${note}:1`, noteId: note, attachments: [], syncedAt: AT, contentHash: 'hash', reason: 'sync' };
  const push = (body: object) => mine.ask('POST', '/api/v1/sync/push', { notes: [], attachments: [], versions: [], savedSearches: [], deletions: [], ...body });
  const sent = await push({
    notes: [{ ...oldContents, id: note, attachments }, { ...oldContents, id: gone, attachments: [] }], versions: [version], attachments: [{ id: file, data: btoa('a file') }],
    savedSearches: [{ id: search, name: 'name', query: 'query', order: 1, createdAt: AT, modifiedAt: AT, deleted: false, version: 1 }],
  });
  expect(sent.status).toBe(200);
  expect((await push({ deletions: [{ id: gone, deletedAt: '2026-11-02T10:00:00.000Z' }] })).status).toBe(200);
  const pulled = read<{ nextCursor: string; hasMore: boolean; notes: unknown[] }>(await pullOld(mine));
  expect(pulled).toMatchObject({ hasMore: false, notes: [{ id: note, attachments: [{ id: file }] }] });
  return { note, gone, search, version: version.versionKey, file, push, cursor: pulled.nextCursor };
}
const pullOld = (mine: TestDevice, cursor = '') =>
  mine.ask('POST', '/api/v1/sync/pull', { cursor, limit: 100, knownNoteIds: [], knownAttachmentIds: [] }, { 'Jottery-Format': '2' });

export const MOVE_CASES: Record<string, (lab: MoveLab) => Promise<void>> = {
  'gives a device its own move again, and refuses another with its name': async lab => {
    const [one, other] = await lab.ready();
    const [mine, theirs] = [mover(one), mover(other)];
    const started = await mine.start({ takeOver: false });
    expect(started.generation).toBeGreaterThan(1);
    expect(await mine.start()).toEqual(started);
    expect(await mine.start({ takeOver: true })).toEqual(started);
    const { move } = await one.vault() as unknown as { move: { device: string; lastActivity: string; startedAt: string } };
    expect(move).toEqual({ device: expect.any(String), startedAt: expect.any(String), lastActivity: expect.any(String), mine: true });
    expect((await other.vault()).move).toEqual({ ...move, mine: false });
    for (const takeOver of [false, true]) {
      const refused = await theirs.starting({ takeOver });
      expect([refused.status, read(refused)]).toEqual([409, expect.objectContaining({ code: 'move_in_progress', device: move.device, lastActivity: move.lastActivity })]);
    }
    for (const body of [{ takeOver: null }, { takeOver: 'yes' }]) expect((await mine.starting(body)).status).toBe(400);
  },

  'lets another take over after a quarter of an hour, and keeps nothing of what was there': async lab => {
    const [one, other] = await lab.ready();
    const [mine, theirs] = [mover(one), mover(other)];
    const { moveId, generation } = await mine.start();
    await mine.put(moveId, wireItem());
    await lab.beQuiet(one, 14);
    expect((await theirs.starting({ takeOver: true })).status).toBe(409);
    await lab.beQuiet(one, 15);
    expect((await theirs.starting({ takeOver: false })).status).toBe(409);
    const taken = await theirs.start({ takeOver: true });
    expect(taken.moveId).not.toBe(moveId);
    expect(taken.generation).toBeGreaterThan(1);
    expect(generation).toBeGreaterThan(1);
    expect(await theirs.list()).toEqual({ ...taken, items: [], blobs: [], after: null });
    expect(await one.code(mine.putting(moveId, wireItem()))).toEqual([409, 'move_lost']);
    expect(await mine.putFile(moveId, uuid())).toBe(409);
    expect(await one.code(mine.commit(moveId))).toEqual([409, 'move_lost']);
    expect(await one.code(mine.givingUp(moveId))).toEqual([409, 'move_lost']);
    expect((await mine.listing()).status).toBe(404);
    expect(await one.code(mine.starting())).toEqual([409, 'move_in_progress']);
  },

  'lets another take over at once if the device was deleted': async lab => {
    const [one, other] = await lab.ready();
    await mover(one).start();
    await lab.revoke(one);
    const refused = await mover(other).starting();
    expect(read(refused)).toMatchObject({ code: 'move_in_progress', device: null });
    await mover(other).start({ takeOver: true });
  },

  'lists what has arrived, a page at a time': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    expect((await mine.listing()).status).toBe(404);
    const { moveId, generation } = await mine.start();
    expect(await mine.list()).toEqual({ moveId, generation, items: [], blobs: [], after: null });
    const items = Array.from({ length: 1999 }, (_, index) => wireItem({ kind: index % 2 ? 'note' : 'search' }));
    await mine.put(moveId, ...items.slice(0, 1000));
    await mine.put(moveId, ...items.slice(1000));
    const files = [uuid(), uuid(), uuid()].sort();
    for (const id of files) expect(await mine.putFile(moveId, id)).toBe(201);
    const first = await mine.list();
    expect([first.items.length, first.blobs]).toEqual([1999, files.slice(0, 1)]);
    const byName = (all: { kind: string; id: string; rev: string }[]) => all.map(({ kind, id, rev }) => `${kind} ${id} ${rev}`).sort();
    expect(byName(first.items)).toEqual(byName(items));
    expect(await mine.list(first.after!)).toEqual({ moveId, generation, items: [], blobs: files.slice(1), after: null });
    for (const after of ['', 'nonsense!']) expect((await mine.listing(after)).status).toBe(400);
  },

  'replaces an item whatever it was built on, and takes versions without their note': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    const { moveId } = await mine.start();
    const [note, lonely] = [wireItem(), versionOf(wireItem())];
    await mine.put(moveId, note, lonely);
    await mine.put(moveId, { ...note, data: bytes(40) }, next(lonely, { ancestors: [] }));
    const other = wireItem({ id: note.id });
    await mine.put(moveId, other);
    const { items } = await mine.list();
    expect(items).toHaveLength(2);
    expect(items).toContainEqual({ kind: 'note', id: note.id, rev: other.rev });
    expect((await one.all())).toEqual([]);
  },

  'refuses what breaks a rule of a move, and stores none of it': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    const { moveId } = await mine.start();
    const good = wireItem();
    for (const over of [{ kind: 'Note' }, { id: '' }, { id: 'a\nb' }, { rev: 'short' }, { data: bytes(28) }]) {
      expect((await mine.putting(moveId, good, wireItem(over))).status, JSON.stringify(over)).toBe(400);
    }
    expect((await mine.putting(moveId, good, good)).status).toBe(400);
    expect((await mine.putting(moveId, ...Array.from({ length: 1001 }, () => wireItem()))).status).toBe(413);
    // Sixteen MiB, though the account's own limit is five. One by itself always goes
    const large = Array.from({ length: 3 }, () => wireItem({ data: bytes(6 * 1024 * 1024) }));
    expect((await mine.putting(moveId, ...large)).status).toBe(413);
    expect((await mine.putting(moveId, wireItem({ data: bytes(12 * 1024 * 1024) }))).status).toBe(413);
    expect((await mine.list()).items).toEqual([]);
    await mine.put(moveId, ...large.slice(1));
    expect(await one.code(mine.putting('another', good))).toEqual([409, 'move_lost']);
    expect((await one.ask('PUT', `${NEXT}/items`, { items: [good] })).status).toBe(400);
  },

  'keeps the first file of an id in the copy, and takes one over the account\'s limit': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    const { moveId } = await mine.start();
    const id = uuid();
    expect(await mine.putFile(moveId, id, new Uint8Array(6 * 1024 * 1024))).toBe(201);
    expect(await mine.putFile(moveId, id)).toBe(200);
    expect(await mine.putFile(moveId, uuid(), new Uint8Array(28))).toBe(400);
    expect(await mine.putFile('another', uuid())).toBe(409);
    expect((await one.get(id)).status).toBe(404);
    expect((await mine.list()).blobs).toEqual([id]);
  },

  'switches to the copy, and then answers the same commit again': async lab => {
    const [one, other] = await lab.ready();
    const mine = mover(one);
    const [note, gone, file] = [wireItem(), wireItem(), uuid()];
    await one.push(note, gone, versionOf(note), versionOf(gone));
    await one.put(file);
    const { moveId, generation } = await mine.start();
    const held = await one.all();
    const copies = held.map(item => ({ ...item, rev: rev(), ancestors: [], blobs: item.id === note.id ? [file] : [], gone: item.id === gone.id, data: bytes(50) }));
    await mine.put(moveId, ...copies);
    expect(await mine.putFile(moveId, file, new Uint8Array(33))).toBe(201);
    const sent = await mine.commit(moveId);
    expect(sent.status).toBe(200);
    const { keyUpdatedAt } = read<{ keyUpdatedAt: string }>(sent);
    expect(read(sent)).toEqual({ generation, keyUpdatedAt });
    expect(await one.vault()).toEqual({ state: 'ready', generation, ...NEW_KEY, keyUpdatedAt, move: null, sealedSync: true });
    // By its key alone, whatever else it says
    const again = await one.ask('POST', `${NEXT}/commit`, { moveId, ...NEW_KEY, wrappedKey: 'again', items: 0, blobs: 0, readUpTo: '' });
    expect([again.status, read(again)]).toEqual([200, { generation, keyUpdatedAt }]);
    expect(await one.code(mine.givingUp(moveId))).toEqual([409, 'move_lost']);
    expect(await one.code(mine.putting(moveId, wireItem()))).toEqual([409, 'move_lost']);

    expect(await other.code(other.pushing([wireItem()]))).toEqual([409, 'vault_changed']);
    const now = as(other, { generation, keyId: OTHER_ID });
    // But for the versions of what was deleted
    const kept = copies.filter(({ noteId }) => noteId !== gone.id);
    expect(sorted(names(await now.all()))).toEqual(sorted(names(kept)));
    expect(await now.item('note', note.id)).toEqual(copies.find(({ id, kind }) => id === note.id && kind === 'note'));
    expect((await now.get(file)).bytes).toHaveLength(33);
  },

  'says what is wrong with a commit, the first thing first, and changes nothing': async lab => {
    const [one, other] = await lab.ready();
    const mine = mover(one);
    const note = wireItem();
    await one.push(note);
    const { moveId } = await mine.start();
    const before = await one.vault();
    const code = (over?: object, name = moveId) => one.code(mine.commit(name, over));
    const late = { readUpTo: 'nonsense', items: 5 };
    for (const over of [{ keyId: 'short' }, { wrappedKey: '' }, { keyId: one.account.keyId }, { items: null }, { readUpTo: null }]) expect((await mine.commit(moveId, over)).status, JSON.stringify(over)).toBe(400);
    expect((await mine.commit(moveId, { wrappedKey: 'x'.repeat(8193) })).status).toBe(413);
    expect((await mine.commit(moveId, { leftBehind: { blobs: Array.from({ length: 6000 }, (_, index) => `${index}`.padEnd(190, 'x')) } })).status).toBe(413);
    expect(await code({ keyUpdatedAt: 'earlier' }, 'another')).toEqual([409, 'move_lost']);
    for (const keyUpdatedAt of ['earlier', null]) expect(await code({ ...late, keyUpdatedAt })).toEqual([409, 'key_changed']);
    expect(await code(late)).toEqual([409, 'copy_changed']);
    expect(await code({ readUpTo: 'v2.9.9' })).toEqual([409, 'copy_changed']);
    for (const over of [{ items: 1 }, { blobs: 1 }]) {
      const short = await mine.commit(moveId, over);
      expect(read(short)).toEqual({ code: 'copy_incomplete', error: expect.any(String) });
    }
    expect(read(await mine.commit(moveId))).toMatchObject({ code: 'copy_incomplete', absent: { items: [{ kind: 'note', id: note.id }], blobs: [] } });
    await mine.put(moveId, note);

    // Everybody else goes on meanwhile
    const { nextCursor } = await one.page();
    const file = uuid();
    await other.push(next(note, { blobs: [file] }));
    expect(await code({ readUpTo: nextCursor })).toEqual([409, 'copy_changed']);
    const { nextCursor: then } = await one.page();
    await other.put(file);
    expect(await code({ readUpTo: then })).toEqual([409, 'copy_changed']);
    await other.putKey({ replace: true });
    expect(await code({ keyUpdatedAt: before.keyUpdatedAt })).toEqual([409, 'key_changed']);
    expect(await one.vault()).toMatchObject({ generation: 1, keyId: before.keyId });
  },

  'names what the copy lacks, files that nothing names too, unless it is left behind': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    const [note, gone, search, file] = [wireItem(), wireItem({ gone: true }), wireItem({ kind: 'search' }), uuid()];
    const version = versionOf(note);
    await one.push(note, gone, search, version);
    await one.put(file);
    const { moveId } = await mine.start();
    const absent = async (over?: object) => read<{ absent: { items: { kind: string; id: string }[]; blobs: string[] } }>(await mine.commit(moveId, over)).absent;
    const all = await absent();
    expect([sorted(names(all.items)), all.blobs]).toEqual([sorted(names([note, gone, search, version])), [file]]);
    const leftBehind = { items: [{ kind: 'note', id: note.id }, { kind: 'note', id: 'never there' }] };
    expect(sorted(names((await absent({ leftBehind })).items))).toEqual(sorted(names([gone, search, version])));
    // The versions of what is deleted in the copy go with it
    await mine.put(moveId, next(note, { gone: true }), gone, search);
    expect(await absent()).toEqual({ items: [], blobs: [file] });
    expect((await mine.commit(moveId, { leftBehind: { blobs: [file] } })).status).toBe(200);
    expect((await as(one, { generation: (await one.vault()).generation, keyId: OTHER_ID }).get(file)).status).toBe(404);
  },

  'names a thousand at most': async lab => {
    const [one] = await lab.ready();
    await one.push(...Array.from({ length: 999 }, () => wireItem()));
    for (const id of [uuid(), uuid(), uuid()]) await one.put(id);
    const { moveId } = await mover(one).start();
    const { absent } = read<{ absent: { items: unknown[]; blobs: string[] } }>(await mover(one).commit(moveId, { readUpTo: (await lastPage(one)).nextCursor }));
    expect([absent.items.length, absent.blobs.length]).toEqual([999, 1]);
  },

  'moves an account of version 1, which is closed to it from then on': async lab => {
    const [one, other] = await lab.legacy();
    const mine = mover(one);
    const old = await fillOld(one);
    const wrapped = { blob: 'old', kdfVersion: 1, kdfIterations: 1_000_000, replace: false };
    const { moveId, generation } = await mine.start();
    expect(generation).toBe(1);
    const code = async (over: object) => one.code(mine.commit(moveId, { keyUpdatedAt: null, readUpTo: old.cursor, ...over }));

    expect((await one.ask('GET', '/api/v1/auth/wrapped-key', undefined, { 'Jottery-Format': '2' })).status).toBe(404);
    expect((await other.ask('PUT', '/api/v1/auth/wrapped-key', wrapped)).status).toBeLessThan(300);
    expect(await code({})).toEqual([409, 'key_changed']);
    const { updatedAt, ...key } = read<{ updatedAt: string }>(await one.ask('GET', '/api/v1/auth/wrapped-key', undefined, { 'Jottery-Format': '2' }));
    expect(key).toMatchObject({ blob: 'old', kdfVersion: 1, kdfIterations: 1_000_000 });
    expect(await code({ keyUpdatedAt: updatedAt, readUpTo: '' })).toEqual([409, 'copy_changed']);

    const reply = await mine.commit(moveId, { keyUpdatedAt: updatedAt, readUpTo: old.cursor });
    const { absent } = read<{ absent: { items: { kind: string; id: string }[]; blobs: string[] } }>(reply);
    const all: Name[] = [['note', old.note], ['note', old.gone], ['search', old.search], ['version', old.version]];
    expect([sorted(names(absent.items)), absent.blobs]).toEqual([sorted(all), [old.file]]);
    await mine.put(moveId, ...all.map(([kind, id]) => wireItem({ kind, id, gone: id === old.gone, ...(kind === 'version' && { noteId: old.note }) })));
    expect(await mine.putFile(moveId, old.file)).toBe(201);

    // Another device still syncs as it always has
    const late = uuid();
    expect((await old.push({ notes: [{ ...oldContents, id: late, attachments: [] }] })).status).toBe(200);
    expect(await code({ keyUpdatedAt: updatedAt })).toEqual([409, 'copy_changed']);
    await mine.put(moveId, wireItem({ id: late }));
    const { nextCursor: readUpTo } = read<{ nextCursor: string }>(await pullOld(one, old.cursor));
    expect(await code({ keyUpdatedAt: updatedAt, readUpTo })).toEqual([200, undefined]);

    expect(await one.vault()).toMatchObject({ state: 'ready', generation, ...NEW_KEY });
    const now = as(other, { generation, keyId: OTHER_ID });
    expect(await now.all()).toHaveLength(5);
    expect(await other.code(pullOld(other))).toEqual([426, 'update_required']);
    for (const path of [`/api/v1/sync/attachments/${old.file}`, '/api/v1/auth/wrapped-key']) {
      expect(await other.code(other.ask('GET', path, undefined, { 'Jottery-Format': '2' }))).toEqual([426, 'update_required']);
    }
    expect(await other.code(old.push({}))).toEqual([426, 'update_required']);
  },

  'gives up a move once, and leaves the account as it was': async lab => {
    const [one, other] = await lab.ready();
    const mine = mover(one);
    const note = wireItem();
    await one.push(note);
    const first = await mine.start();
    await mine.put(first.moveId, wireItem());
    expect(await one.code(mine.givingUp('another'))).toEqual([409, 'move_lost']);
    expect((await one.ask('DELETE', NEXT)).status).toBe(400);
    const given = await mine.givingUp(first.moveId);
    expect([given.status, given.bytes.length]).toEqual([204, 0]);
    expect(await one.code(mine.givingUp(first.moveId))).toEqual([409, 'move_lost']);
    expect(await one.vault()).toMatchObject({ state: 'ready', generation: 1, move: null });
    expect(await other.all()).toEqual([note]);
    const again = await mover(other).start();
    expect(again.moveId).not.toBe(first.moveId);
    expect((await mover(other).list()).items).toEqual([]);
  },

  'ends a move as the account is emptied, and starts none of nothing': async lab => {
    const [one] = await lab.ready();
    const mine = mover(one);
    const { moveId } = await mine.start();
    await lab.empty(one);
    expect(await one.code(mine.commit(moveId))).toEqual([409, 'move_lost']);
    expect((await mine.listing()).status).toBe(404);
    for (const takeOver of [false, true]) expect(await one.code(mine.starting({ takeOver }))).toEqual([409, 'vault_changed']);
    expect(await one.vault()).toMatchObject({ state: 'empty', move: null });
  },

  'starts none where sealed sync is off': async lab => {
    const [one] = await lab.whereOff();
    expect(await one.code(mover(one).starting())).toEqual([403, 'sealed_sync_off']);
    expect((await one.vault()).move).toBeNull();
  },

  'takes a copy of twice what the account has, or of its quota': async lab => {
    const MiB = 1024 * 1024;
    const [one] = await lab.withQuota(2 * MiB);
    const mine = mover(one);
    const { moveId } = await mine.start();
    await mine.put(moveId, wireItem({ data: bytes(1.5 * MiB) }));
    expect(await one.code(mine.putting(moveId, wireItem({ data: bytes(0.6 * MiB) })))).toEqual([507, 'storage_quota_exceeded']);
    expect(await mine.putFile(moveId, uuid(), new Uint8Array(0.6 * MiB))).toBe(507);
    expect((await mine.list())).toMatchObject({ items: [{}], blobs: [] });
    await one.push(wireItem({ data: bytes(1.5 * MiB) }));
    expect(await mine.putFile(moveId, uuid(), new Uint8Array(1.2 * MiB))).toBe(201);
    expect(await mine.putFile(moveId, uuid(), new Uint8Array(0.6 * MiB))).toBe(507);
  },
};

async function lastPage(mine: TestDevice): Promise<PageReply> {
  for (let page = await mine.page('', 500); ; page = await mine.page(page.nextCursor, 500)) if (!page.hasMore) return page;
}
