/**
 * A server of version 2 of the sync protocol, in memory, for the tests of the client. It does
 * what docs/sync-protocol.md says; sealedAcceptance.ts holds it to that, and the real server to
 * the same. A test can also have it misbehave, through `before`, `after` and what it stores.
 */
import type { TestAccount, WireItem } from './sealedAcceptance';
import { API_KEY, KEY_ID, SERVER } from './secrets';

const MB = 1024 * 1024;
const PAGE_BYTES = 16 * MB;
const MAX_ITEM_BYTES = 11 * MB;

interface Held { item: WireItem; seq: number }
interface Account {
  id: string;
  state: 'ready' | 'empty' | 'legacy';
  generation: number;
  keyId: string;
  wrappedKey: string;
  keyUpdatedAt: string;
  move: object | null;
  items: Map<string, Held>;
  blobs: Map<string, Uint8Array>;
  inbox: object[];
  seq: number;
}

interface KeyRequest { generation?: number; keyId?: string; wrappedKey?: string; replace?: boolean }

export interface FakeRequest { method: string; path: string; query: URLSearchParams; body: unknown; apiKey: string; ifMatch?: string }

const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const refuse = (status: number, code?: string) => json({ error: 'refused', ...(code && { code }) }, status);
const nameOf = ({ kind, id }: { kind: string; id: string }) => `${kind} ${id}`;
const dataLength = (data: string) => (data.length / 4) * 3 - (data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0);
const utf8 = (text: string) => new TextEncoder().encode(text).length;

function sizeOf({ kind, id, ancestors, blobs, gone, data }: WireItem): number {
  const links = gone ? [] : [...new Set(blobs)].map(blob => 2 * (36 + utf8(kind) + utf8(id) + utf8(blob)));
  return dataLength(data) + JSON.stringify(ancestors).length + links.reduce((sum, size) => sum + size, 0);
}

const isId = (id: unknown) => typeof id === 'string' && id !== '' && utf8(id) <= 200 && !/\p{Cc}/u.test(id);
const isRev = (rev: unknown) => typeof rev === 'string' && /^[A-Za-z0-9_-]{22}$/.test(rev);

/** The status that an item by itself is refused with */
function faultOf(item: WireItem): 400 | 413 | undefined {
  const isBad = !/^[a-z]{1,20}$/.test(item.kind) || !isId(item.id) || !(item.noteId === null || isId(item.noteId))
    || (item.kind === 'version' && (item.noteId === null || item.gone))
    || !isRev(item.rev) || !item.ancestors.every(isRev) || !item.blobs.every(isId)
    || item.data.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(item.data) || dataLength(item.data) < 29;
  if (isBad) return 400;
  return dataLength(item.data) > MAX_ITEM_BYTES ? 413 : undefined;
}

export class FakeSealedServer {
  readonly endpoint = SERVER;
  /** Every request that arrived, in order */
  requests: FakeRequest[] = [];
  /** Answers in place of the server, before anything is stored */
  before?: (request: FakeRequest) => Promise<Response | undefined>;
  /** Sees an answer before the client does, and can change or lose it */
  after?: (request: FakeRequest, response: Response) => Promise<Response | undefined>;
  /** Over its quota: takes deletions, and what it holds already */
  isFull = false;
  uploadLimit = 5 * MB;
  /** Items that it refuses with a 400, by themselves or with others */
  isBad: (item: WireItem) => boolean = () => false;
  /** Its operator lets no account in */
  isSealedSyncOff = false;
  /** What answers version 1's requests, if a test has any */
  old?: { answer(request: FakeRequest): Response | undefined };
  private accounts = new Map<string, Account>();
  private keysWritten = 0;

  /** A new account with a vault, or another device of one */
  account(like?: TestAccount): TestAccount {
    const apiKey = `${API_KEY}-${this.accounts.size + 1}`;
    this.accounts.set(apiKey, like ? this.vaultOf(like) : {
      id: apiKey, state: 'ready', generation: 1, keyId: KEY_ID, wrappedKey: 'opaque', keyUpdatedAt: 'then', move: null,
      items: new Map(), blobs: new Map(), inbox: [], seq: 0,
    });
    const { generation, keyId } = this.accounts.get(apiKey)!;
    return { endpoint: this.endpoint, apiKey, generation, keyId };
  }

  /** A new account that has nothing, not even a key */
  newAccount(): TestAccount {
    const made = this.account();
    Object.assign(this.vaultOf(made), { state: 'empty', generation: 0 });
    return made;
  }

  /** The person deletes the server's notes */
  empty(account: TestAccount): void {
    const vault = this.vaultOf(account);
    Object.assign(vault, { state: 'empty', generation: vault.generation + 1, items: new Map(), blobs: new Map(), move: null, seq: 0 });
  }

  /** What the server holds, for a test to look at or to change behind the client's back */
  vaultOf({ apiKey }: Pick<TestAccount, 'apiKey'>): Account {
    return this.accounts.get(apiKey)!;
  }

  revoke({ apiKey }: TestAccount): void {
    this.accounts.delete(apiKey);
  }

  /** Put an item there whatever it was built on, at the end of the sequence */
  plant(account: TestAccount, item: WireItem): void {
    const vault = this.vaultOf(account);
    vault.items.set(nameOf(item), { item, seq: ++vault.seq });
  }

  held(account: TestAccount, kind: string, id: string): WireItem | undefined {
    return this.vaultOf(account).items.get(nameOf({ kind, id }))?.item;
  }

  fetch = async (url: string | URL | Request, init: RequestInit = {}): Promise<Response> => {
    const { pathname, searchParams } = new URL(String(url));
    const method = init.method ?? 'GET';
    const bytes = typeof init.body === 'string' || !init.body ? init.body : new Uint8Array(init.body as Uint8Array);
    const headers = new Headers(init.headers);
    const isJson = headers.get('Content-Type') === 'application/json';
    const body = isJson && bytes instanceof Uint8Array ? new TextDecoder().decode(bytes) : bytes;
    const ifMatch = headers.get('If-Match');
    const request: FakeRequest = {
      method,
      path: pathname,
      query: searchParams,
      body: parse(body),
      apiKey: headers.get('Authorization')?.replace('Bearer ', '') ?? '',
      ...(ifMatch !== null && { ifMatch }),
    };
    this.requests.push(request);
    init.signal?.throwIfAborted();
    const response = await this.before?.(request) ?? this.answer(request);
    const seen = await this.after?.(request, response) ?? response;
    init.signal?.throwIfAborted();
    return seen;
  };

  private answer(request: FakeRequest): Response {
    const { method, path, query, body, apiKey, ifMatch } = request;
    const account = this.accounts.get(apiKey);
    if (!account) return refuse(401);
    const old = this.old?.answer(request);
    if (old) return old;
    if (path === '/api/v1/sync/status') return json({ clientId: apiKey, deviceName: 'test', serverLastModified: '', noteCount: 0 });
    if (path === '/api/v1/inbox') return json(account.inbox);
    if (path === '/api/v2/vault') {
      const isReady = account.state === 'ready';
      return json({
        state: account.state, generation: account.generation, keyId: isReady ? account.keyId : null,
        wrappedKey: isReady ? account.wrappedKey : null, keyUpdatedAt: isReady ? account.keyUpdatedAt : null,
        move: account.move, sealedSync: !this.isSealedSyncOff,
      });
    }
    if (path === '/api/v2/vault/key' && method === 'PUT') return this.putKey(account, body as KeyRequest | undefined, ifMatch);

    const named = (method === 'POST' ? body : Object.fromEntries(query)) as { generation?: unknown; keyId?: unknown } | undefined;
    const isTheVault = account.state === 'ready' && Number(named?.generation) === account.generation && named?.keyId === account.keyId;
    if (!isTheVault) return refuse(409, 'vault_changed');

    const [, , , route, first, second] = path.split('/').map(decodeURIComponent);
    if (route === 'blobs') return method === 'PUT' ? this.putBlob(account, first, body as Uint8Array) : getBlob(account, first);
    if (route === 'items') {
      const held = account.items.get(nameOf({ kind: first, id: second }));
      return held ? json(held.item) : refuse(404);
    }
    if (path === '/api/v2/sync/push') return this.push(account, (body as { items: WireItem[] }).items);
    if (path === '/api/v2/sync/pull') return pull(account, body as { cursor: string; limit?: number });
    return refuse(404);
  }

  private putKey(account: Account, sent: KeyRequest | undefined, ifMatch?: string): Response {
    const { generation, keyId, wrappedKey, replace } = sent ?? {};
    const isBad = !Number.isSafeInteger(generation) || generation! < 1 || !isRev(keyId) || typeof wrappedKey !== 'string' || wrappedKey === '';
    if (isBad || (ifMatch === undefined && typeof replace !== 'boolean')) return refuse(400);
    if (utf8(wrappedKey!) > 8192) return refuse(413);

    if (ifMatch === undefined && !replace && account.state === 'empty' && generation! >= account.generation) {
      if (this.isSealedSyncOff) return refuse(403, 'sealed_sync_off');
      if (account.move) return refuse(409, 'move_in_progress');
    } else {
      if (account.state !== 'ready' || account.generation !== generation || account.keyId !== keyId) return refuse(409, 'vault_changed');
      const isLost = ifMatch === undefined ? !replace : ifMatch.replace(/^"(.*)"$/, '$1') !== account.keyUpdatedAt;
      if (isLost) return refuse(409, 'key_changed');
    }
    const keyUpdatedAt = `written ${++this.keysWritten}`;
    Object.assign(account, { state: 'ready', generation, keyId, wrappedKey, keyUpdatedAt });
    return json({ generation, keyUpdatedAt });
  }

  private push(account: Account, items: WireItem[]): Response {
    if (items.length > 1000) return refuse(413);
    const fault = items.map(faultOf).find(Boolean) ?? (items.some(this.isBad) ? 400 : undefined);
    if (fault) return refuse(fault);
    if (new Set(items.map(nameOf)).size < items.length) return refuse(400);
    if (items.length > 1 && items.reduce((sum, item) => sum + sizeOf(item), 0) > this.uploadLimit) return refuse(413);

    const headOf = (kind: string, id: string) => account.items.get(nameOf({ kind, id }))?.item;
    const before = { items: new Map(account.items), seq: account.seq };
    const accepted: WireItem[] = [];
    const rejected: WireItem[] = [];
    const skipped: WireItem[] = [];
    const isVersion = (item: WireItem) => item.kind === 'version';
    for (const item of [...items.filter(item => !isVersion(item)), ...items.filter(isVersion)]) {
      const head = headOf(item.kind, item.id);
      const note = isVersion(item) ? headOf('note', item.noteId!) : undefined;
      if (head && (isVersion(item) || head.rev === item.rev)) {
        accepted.push(head);
      } else if (isVersion(item) ? !note || note.gone : head && !item.ancestors.includes(head.rev)) {
        (isVersion(item) ? skipped : rejected).push(item);
      } else if (this.isFull && !item.gone) {
        Object.assign(account, before);
        return refuse(507, 'storage_quota_exceeded');
      } else {
        const stored = { ...item, blobs: item.gone ? [] : [...new Set(item.blobs)].sort() };
        account.items.set(nameOf(item), { item: stored, seq: ++account.seq });
        if (item.gone && item.kind === 'note') {
          for (const [name, { item: other }] of account.items) if (isVersion(other) && other.noteId === item.id) account.items.delete(name);
        }
        accepted.push(stored);
      }
    }

    const missing = [...new Set(accepted.flatMap(item => item.blobs))].filter(id => !account.blobs.has(id)).sort();
    return json({
      accepted: accepted.map(({ kind, id, rev }) => ({ kind, id, rev })),
      rejected: rejectionsOf(account, rejected),
      skipped: skipped.map(({ kind, id }) => ({ kind, id })),
      missingBlobs: missing.slice(0, 1000),
    });
  }

  private putBlob(account: Account, id: string, data: Uint8Array): Response {
    if (data.length > this.uploadLimit) return refuse(413);
    if (data.length < 29) return refuse(400);
    if (account.blobs.has(id)) return new Response(null, { status: 200 });
    if (this.isFull) return refuse(507, 'storage_quota_exceeded');
    account.blobs.set(id, data);
    for (const held of inOrder(account).filter(({ item }) => item.blobs.includes(id))) held.seq = ++account.seq;
    return new Response(null, { status: 201 });
  }
}

function parse(body: string | Uint8Array | null | undefined): unknown {
  if (typeof body !== 'string') return body ?? undefined;
  try {
    return JSON.parse(body);
  } catch {
    return undefined;
  }
}

const inOrder = (account: Account) => [...account.items.values()].sort((a, b) => a.seq - b.seq);

function getBlob(account: Account, id: string): Response {
  const data = account.blobs.get(id);
  return data ? new Response(data as BodyInit) : refuse(404);
}

function pull(account: Account, { cursor, limit = 100 }: { cursor: string; limit?: number }): Response {
  const [, generation, seq] = /^v2\.(\d+)\.(\d+)$/.exec(cursor) ?? [];
  const from = Number(generation) === account.generation && Number(seq) <= account.seq ? Number(seq) : 0;
  const waiting = inOrder(account).filter(held => held.seq > from);
  const page: Held[] = [];
  let size = 0;
  for (const held of waiting.slice(0, Math.min(Math.max(limit, 1), 500))) {
    size += sizeOf(held.item);
    if (page.length > 0 && size > PAGE_BYTES) break;
    page.push(held);
  }
  const remaining = waiting.length - page.length;
  return json({
    items: page.map(({ item }) => item),
    nextCursor: `v2.${account.generation}.${page.at(-1)?.seq ?? from}`,
    hasMore: remaining > 0,
    remaining,
    inboxCount: account.inbox.length,
  });
}

/** Each with the server's copy and the version that both have, as far as one reply goes */
function rejectionsOf(account: Account, rejected: WireItem[]): object[] {
  let size = 0;
  let isOver = false;
  return rejected.map(({ kind, id, rev, ancestors }, index) => {
    const head = account.items.get(nameOf({ kind, id }))!.item;
    const theirs = new Set([head.rev, ...head.ancestors]);
    const versions = inOrder(account).map(({ item }) => item).filter(item => item.kind === 'version' && item.noteId === id);
    const common = [rev, ...ancestors].filter(each => theirs.has(each)).map(each => versions.find(version => version.rev === each)).find(Boolean);
    const ancestor = kind === 'note' ? common : undefined;
    size += sizeOf(head) + (ancestor ? sizeOf(ancestor) : 0);
    isOver ||= index > 0 && size > PAGE_BYTES;
    return { kind, id, ...(!isOver && { head, ...(ancestor && { ancestor }) }) };
  });
}
