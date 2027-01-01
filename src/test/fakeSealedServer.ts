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

/** The second copy of an account that a device prepares */
interface Move {
  moveId: string;
  /** The device's key for the server, which is its name here */
  by: string;
  generation: number;
  startedAt: string;
  activeAt: string;
  items: Map<string, WireItem>;
  blobs: Map<string, Uint8Array>;
}

interface Account {
  id: string;
  state: 'ready' | 'empty' | 'legacy';
  generation: number;
  keyId: string;
  wrappedKey: string;
  keyUpdatedAt: string;
  move: Move | null;
  /** The highest generation that anything was ever stored under */
  highest: number;
  items: Map<string, Held>;
  blobs: Map<string, Uint8Array>;
  inbox: object[];
  seq: number;
}

/** What an account holds that has not moved yet */
export interface OldContents {
  items: { kind: string; id: string; noteId?: string }[];
  blobs: string[];
  /** Where its last change is, as a cursor of version 1 says it */
  seq: number;
  keyUpdatedAt: string | null;
  bytes: number;
}

interface CommitRequest {
  moveId?: string; keyId?: string; wrappedKey?: string; keyUpdatedAt?: string | null; items?: number; blobs?: number; readUpTo?: string;
  leftBehind?: { items?: { kind: string; id: string }[]; blobs?: string[] };
}

interface KeyRequest { generation?: number; keyId?: string; wrappedKey?: string; replace?: boolean }

export interface FakeRequest { method: string; path: string; query: URLSearchParams; body: unknown; apiKey: string; ifMatch?: string; format?: string }

const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const refuse = (status: number, code?: string) => json({ error: 'refused', ...(code && { code }) }, status);
const nameOf = ({ kind, id }: { kind: string; id: string }) => `${kind} ${id}`;
const dataLength = (data: string) => (data.length / 4) * 3 - (data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0);
const utf8 = (text: string) => new TextEncoder().encode(text).length;
const IDLE_MS = 15 * 60_000;
const MOVE_PAGE = 2000;
const MAX_LIST_BYTES = MB;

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
  /** What a file may have at most in a move */
  payloadLimit = 100 * MB;
  /** What an account may store, for the copy of a move */
  quota = Infinity;
  /** Items that it refuses with a 400, by themselves or with others */
  isBad: (item: WireItem) => boolean = () => false;
  /** Its operator lets no account in */
  isSealedSyncOff = false;
  /** What answers version 1's requests, if a test has any */
  old?: { answer(request: FakeRequest): Response | undefined; contents?(): OldContents; close?(): void };
  private accounts = new Map<string, Account>();
  private keysWritten = 0;
  private moves = 0;

  /** A new account with a vault, or another device of one */
  account(like?: TestAccount): TestAccount {
    const apiKey = `${API_KEY}-${this.accounts.size + 1}`;
    this.accounts.set(apiKey, like ? this.vaultOf(like) : {
      id: apiKey, state: 'ready', generation: 1, keyId: KEY_ID, wrappedKey: 'opaque', keyUpdatedAt: 'then', move: null, highest: 1,
      items: new Map(), blobs: new Map(), inbox: [], seq: 0,
    });
    const { generation, keyId } = this.accounts.get(apiKey)!;
    return { endpoint: this.endpoint, apiKey, generation, keyId };
  }

  /** A new account that has nothing, not even a key */
  newAccount(): TestAccount {
    const made = this.account();
    Object.assign(this.vaultOf(made), { state: 'empty', generation: 0, highest: 0 });
    return made;
  }

  /** The person deletes the server's notes */
  empty(account: TestAccount): void {
    const vault = this.vaultOf(account);
    Object.assign(vault, { state: 'empty', generation: vault.generation + 1, items: new Map(), blobs: new Map(), move: null, seq: 0 });
    vault.highest = Math.max(vault.highest, vault.generation);
  }

  /** What the server holds, for a test to look at or to change behind the client's back */
  vaultOf({ apiKey }: Pick<TestAccount, 'apiKey'>): Account {
    return this.accounts.get(apiKey)!;
  }

  /** The person deletes a device. Nobody asks for it under its name any more */
  revoke({ apiKey }: TestAccount): void {
    this.accounts.delete(apiKey);
  }

  /** A device starts to move the account, and does no more. Of an empty one too, which no device can ask for */
  beginMove({ apiKey }: TestAccount, takeOver = false): void {
    const account = this.accounts.get(apiKey)!;
    const { state } = account;
    account.state = state === 'empty' ? 'ready' : state;
    this.startMove(account, apiKey, { takeOver });
    account.state = state;
  }

  /** Nothing has been heard of the move of an account for so long that another device may have it */
  forgetActivity(account: TestAccount, ms = IDLE_MS): void {
    const { move } = this.vaultOf(account);
    if (move) move.activeAt = new Date(Date.parse(move.activeAt) - ms).toISOString();
  }

  private deviceOf = ({ by }: Move) => this.accounts.has(by) ? `Device ${by}` : null;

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
    const format = headers.get('Jottery-Format');
    const request: FakeRequest = {
      method,
      path: pathname,
      query: searchParams,
      body: parse(body),
      apiKey: headers.get('Authorization')?.replace('Bearer ', '') ?? '',
      ...(ifMatch !== null && { ifMatch }),
      ...(format !== null && { format }),
    };
    this.requests.push(request);
    init.signal?.throwIfAborted();
    const answer = (async () => {
      const response = await this.before?.(request) ?? this.answer(request);
      return await this.after?.(request, response) ?? response;
    })();
    this.making.add(answer);
    try {
      const seen = await answer;
      init.signal?.throwIfAborted();
      return seen;
    } finally {
      this.making.delete(answer);
    }
  };

  /** The answers that are being made, with whatever a test does in the middle of one */
  private making = new Set<Promise<Response>>();
  /** One of several requests at once can fail or be stopped, and nobody waits for the others then */
  async whenIdle(): Promise<number> {
    const { size } = this.making;
    while (this.making.size > 0) await Promise.allSettled(this.making);
    return size;
  }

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
        move: account.move && { device: this.deviceOf(account.move), startedAt: account.move.startedAt, lastActivity: account.move.activeAt, mine: account.move.by === apiKey },
        sealedSync: !this.isSealedSyncOff,
      });
    }
    if (path.startsWith('/api/v2/vault/next')) return this.moving(account, request);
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

  // -------------------------------------------------------------- A move

  private moving(account: Account, { method, path, query, body, apiKey }: FakeRequest): Response {
    const [route = '', id] = path.slice('/api/v2/vault/next/'.length).split('/').map(decodeURIComponent);
    if (route === '' && method === 'POST') return this.startMove(account, apiKey, body as { takeOver?: unknown } | undefined);
    if (route === '' && method === 'GET') return listCopy(account, apiKey, query.get('after'));
    if (route === 'commit' && method === 'POST') return this.commitMove(account, apiKey, body as CommitRequest | undefined);

    /** The move that is named, if this device holds it. That counts as activity */
    const hold = (moveId: unknown): Move | undefined => {
      const { move } = account;
      if (!move || move.by !== apiKey || move.moveId !== moveId) return undefined;
      move.activeAt = new Date().toISOString();
      return move;
    };
    if (route === 'items' && method === 'PUT') {
      const { moveId, items } = body as { moveId?: unknown; items?: WireItem[] } ?? {};
      if (typeof moveId !== 'string' || !Array.isArray(items)) return refuse(400);
      const fault = this.faultOfAll(items);
      if (fault) return refuse(fault);
      const move = hold(moveId);
      if (!move) return refuse(409, 'move_lost');
      if (items.length > 1 && items.reduce((sum, item) => sum + sizeOf(item), 0) > Math.max(PAGE_BYTES, this.uploadLimit)) return refuse(413);
      const before = new Map(move.items);
      for (const item of items) move.items.set(nameOf(item), { ...item, blobs: item.gone ? [] : [...new Set(item.blobs)].sort() });
      if (!this.isOverQuota(account, move)) return new Response(null, { status: 204 });
      move.items = before;
      return refuse(507, 'storage_quota_exceeded');
    }
    const moveId = query.get('moveId');
    if (moveId === null) return refuse(400);
    if (route === 'blobs' && method === 'PUT') {
      if (!isId(id)) return refuse(400);
      const move = hold(moveId);
      if (!move) return refuse(409, 'move_lost');
      const data = body as Uint8Array;
      if (data.length > this.payloadLimit) return refuse(413);
      if (data.length < 29) return refuse(400);
      if (move.blobs.has(id)) return new Response(null, { status: 200 });
      move.blobs.set(id, data);
      if (!this.isOverQuota(account, move)) return new Response(null, { status: 201 });
      move.blobs.delete(id);
      return refuse(507, 'storage_quota_exceeded');
    }
    if (route === '' && method === 'DELETE') {
      if (!hold(moveId)) return refuse(409, 'move_lost');
      account.move = null;
      return new Response(null, { status: 204 });
    }
    return refuse(404);
  }

  /** The quota, or twice what the account takes now */
  private isOverQuota(account: Account, move: Move): boolean {
    const used = account.state === 'legacy' ? this.old?.contents?.().bytes ?? 0 : sizeOfAll([...account.items.values()].map(({ item }) => item), account.blobs);
    return sizeOfAll([...move.items.values()], move.blobs) > Math.max(this.quota, 2 * used);
  }

  private startMove(account: Account, apiKey: string, sent: { takeOver?: unknown } | undefined): Response {
    if (!sent || !['boolean', 'undefined'].includes(typeof sent.takeOver)) return refuse(400);
    if (this.isSealedSyncOff) return refuse(403, 'sealed_sync_off');
    const { move } = account;
    const now = new Date().toISOString();
    if (move && account.state !== 'empty') {
      const { moveId, generation } = move;
      if (move.by === apiKey) {
        move.activeAt = now;
        return json({ moveId, generation }, 201);
      }
      const isQuiet = !this.accounts.has(move.by) || Date.now() - Date.parse(move.activeAt) >= IDLE_MS;
      if (!sent.takeOver || !isQuiet) {
        return json({ error: 'refused', code: 'move_in_progress', device: this.deviceOf(move), lastActivity: move.activeAt }, 409);
      }
    }
    account.move = null;
    if (account.state === 'empty') return refuse(409, 'vault_changed');
    const generation = Math.max(account.generation, account.highest) + 1;
    if (!Number.isSafeInteger(generation)) return refuse(400);
    account.highest = generation;
    account.move = { moveId: `move-${++this.moves}-${apiKey}`, by: apiKey, generation, startedAt: now, activeAt: now, items: new Map(), blobs: new Map() };
    return json({ moveId: account.move.moveId, generation }, 201);
  }

  private commitMove(account: Account, apiKey: string, sent: CommitRequest | undefined): Response {
    const { moveId, keyId, wrappedKey, keyUpdatedAt = null, items, blobs, readUpTo, leftBehind } = sent ?? {};
    const { items: leftItems = [], blobs: leftBlobs = [] } = leftBehind ?? {};
    const isBad = typeof moveId !== 'string' || !isRev(keyId) || typeof wrappedKey !== 'string' || wrappedKey === '' || !Number.isSafeInteger(items)
      || !Number.isSafeInteger(blobs) || typeof readUpTo !== 'string' || !Array.isArray(leftItems) || !Array.isArray(leftBlobs);
    if (isBad) return refuse(400);
    const lengthOf = (names: string[]) => [...new Set(names)].reduce((sum, name) => sum + utf8(name), 0);
    if (utf8(wrappedKey!) > 8192 || Math.max(lengthOf(leftItems.map(({ kind, id }) => kind + id)), lengthOf(leftBlobs)) > MAX_LIST_BYTES) return refuse(413);

    const { move } = account;
    const isHeld = !!move && move.by === apiKey && move.moveId === moveId;
    if (account.state === 'ready' && account.keyId === keyId) {
      return isHeld ? refuse(400) : json({ generation: account.generation, keyUpdatedAt: account.keyUpdatedAt });
    }
    if (!isHeld) return refuse(409, 'move_lost');
    move.activeAt = new Date().toISOString();
    if (account.state === 'empty') return refuse(409, 'vault_changed');

    const old = account.state === 'legacy' ? this.old?.contents?.() ?? { items: [], blobs: [], seq: 0, keyUpdatedAt: null, bytes: 0 } : undefined;
    if (keyUpdatedAt !== (old ? old.keyUpdatedAt : account.keyUpdatedAt)) return refuse(409, 'key_changed');
    const hasChanged = old
      ? (/^\d+$/.test(readUpTo!) && Number(readUpTo) <= old.seq ? Number(readUpTo) : 0) < old.seq
      : [...account.items.values()].some(({ seq }) => seq > placeOf(account, readUpTo!));
    if (hasChanged) return refuse(409, 'copy_changed');
    if (items !== move.items.size || blobs !== move.blobs.size) return refuse(409, 'copy_incomplete');

    const left = new Set([...leftItems.map(nameOf), ...leftBlobs.map(id => nameOf({ kind: 'file', id }))]);
    const held = old?.items ?? [...account.items.values()].map(({ item }) => item);
    const isGone = (noteId?: string | null) => !!noteId && !!move.items.get(nameOf({ kind: 'note', id: noteId }))?.gone;
    const absent = {
      items: held.filter(item => !move.items.has(nameOf(item)) && !left.has(nameOf(item)) && !(item.kind === 'version' && isGone(item.noteId)))
        .map(({ kind, id }) => ({ kind, id })).slice(0, 1000),
      blobs: [...old?.blobs ?? account.blobs.keys()].filter(id => !move.blobs.has(id) && !left.has(nameOf({ kind: 'file', id }))).sort(),
    };
    absent.blobs = absent.blobs.slice(0, 1000 - absent.items.length);
    if (absent.items.length + absent.blobs.length > 0) return json({ error: 'refused', code: 'copy_incomplete', absent }, 409);

    const kept = [...move.items.values()].filter(item => !(item.kind === 'version' && isGone(item.noteId)));
    if (old) this.old?.close?.();
    Object.assign(account, {
      state: 'ready', generation: move.generation, keyId, wrappedKey, keyUpdatedAt: `written ${++this.keysWritten}`, move: null,
      items: new Map(kept.map((item, index) => [nameOf(item), { item, seq: index + 1 }])), blobs: move.blobs, seq: kept.length,
    });
    return json({ generation: account.generation, keyUpdatedAt: account.keyUpdatedAt });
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

  /** The status that several items are refused with, whatever the account has */
  private faultOfAll(items: WireItem[]): 400 | 413 | undefined {
    if (items.length > 1000) return 413;
    const fault = items.map(faultOf).find(Boolean) ?? (items.some(this.isBad) ? 400 : undefined);
    return fault ?? (new Set(items.map(nameOf)).size < items.length ? 400 : undefined);
  }

  private push(account: Account, items: WireItem[]): Response {
    const fault = this.faultOfAll(items);
    if (fault) return refuse(fault);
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

const sizeOfAll = (items: WireItem[], blobs: Map<string, Uint8Array>) =>
  [...items.map(sizeOf), ...[...blobs.values()].map(({ length }) => length)].reduce((sum, size) => sum + size, 0);

/** A page of what a copy holds, the items first. `after` is its last entry, as text that a client can't read anything into */
function listCopy(account: Account, apiKey: string, after: string | null): Response {
  const { move } = account;
  let from: string[] | undefined;
  try {
    from = after === null ? undefined : JSON.parse(atob(after)) as string[];
  } catch {
    return refuse(400);
  }
  if (move?.by !== apiKey) return refuse(404);
  const inOrderOf = (a: string[], b: string[]) => a[0] === b[0] ? (a[1] < b[1] ? -1 : 1) : a[0] < b[0] ? -1 : 1;
  const all = [
    ...[...move.items.values()].map(({ kind, id }) => [kind, id]).sort(inOrderOf).map(name => ['1', ...name]),
    ...[...move.blobs.keys()].sort().map(id => ['2', id]),
  ];
  const start = from ? all.findIndex(entry => JSON.stringify(entry) === JSON.stringify(from)) + 1 : 0;
  const page = all.slice(start, start + MOVE_PAGE);
  return json({
    moveId: move.moveId, generation: move.generation,
    items: page.filter(([list]) => list === '1').map(([, kind, id]) => ({ kind, id, rev: move.items.get(nameOf({ kind, id }))!.rev })),
    blobs: page.filter(([list]) => list === '2').map(([, id]) => id),
    after: start + MOVE_PAGE < all.length ? btoa(JSON.stringify(page.at(-1))) : null,
  });
}

/** Where a cursor is in the order of this account's changes. One that it can't read, or of another copy, is at the start */
function placeOf(account: Account, cursor: string): number {
  const [, generation, seq] = /^v2\.(\d+)\.(\d+)$/.exec(cursor) ?? [];
  return Number(generation) === account.generation && Number(seq) <= account.seq ? Number(seq) : 0;
}

function pull(account: Account, { cursor, limit = 100 }: { cursor: string; limit?: number }): Response {
  const from = placeOf(account, cursor);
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
