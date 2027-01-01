/**
 * The routes of version 2 of the sync protocol (docs/sync-protocol.md): the vault, push, pull, one
 * item, files, and moving an account. And the three of version 1 that a move reads an account from
 * before sealed sync with.
 *
 * A server isn't trusted. Every reply is read up to a limit and checked field by field before
 * any of it is given on, and whether an item is genuine shows only when it is opened
 * (sealedItems.ts). Errors say what happened in one word: no key, text, name or reply is in them.
 *
 * Nothing is tried again here, except that a push that is too large or has a bad item in it is
 * cut into smaller ones. Locking the app ends every request.
 */

import { SYNC_PULL_BATCH_SIZE, SYNC_PUSH_MAX_BYTES } from '../constants';
import { AppError } from '../errors';
import type { SealedItem } from '../types';
import { arrayBufferToBase64, base64ToUint8Array } from '../utils/base64';
import { keyManager } from './keyManager';
import { normalizeEndpoint, retryAfterSeconds } from './syncClient';

// ---------------------------------------------------------------- Limits

const KB = 1024;
const MB = 1024 * KB;

/** The server's own: more are refused with a 413 */
const MAX_PUSH_ITEMS = 1000;
/** The most a push names. If there are this many there may be more */
export const MAX_MISSING_BLOBS = 1000;
const MAX_ID_BYTES = 200;
const MAX_WRAPPED_KEY_BYTES = 8 * KB;
const MAX_CURSOR_LENGTH = 1024;
/** More items than any account has. How long a pull may go on is reckoned from it */
const MAX_REMAINING = 10_000_000;
/** A version byte, a nonce and a tag, around nothing */
const MIN_SEALED_BYTES = 29;

/** A vault, the status and a refusal: a wrapped key and a few short fields */
const MAX_SMALL_REPLY_BYTES = 64 * KB;
/**
 * A page holds 16 MiB, which takes a third more as JSON, or one item that is larger by itself.
 * A push's first rejection has two items at once, whatever their size: 30 MiB as JSON with the
 * 11 MiB that a server allows an item by default. This has room for a server that allows twice that.
 */
export const MAX_ITEMS_REPLY_BYTES = 64 * MB;
/**
 * The most values and the deepest nesting in a reply as JSON, which are counted before it is read:
 * `{}` takes three bytes as text and twenty times that once read. The most that a server can send
 * is a rejection with two copies that each have 1 MiB of ancestors (47,662) and 1 MiB of names of
 * files (about 353,000, as short names run out): 802,000. A page has 16 MiB at 25 bytes for each
 * ancestor, so 671,000. The deepest are a copy's ancestors, at five.
 */
const MAX_JSON_VALUES = 1_000_000;
const MAX_JSON_DEPTH = 32;
/** What `absent` takes at most: a thousand names of 200 bytes, all of which JSON may escape */
const MAX_REFUSAL_BYTES = 1 * MB;
/** A page of the list of a move: two thousand names */
const MAX_LIST_REPLY_BYTES = 2 * MB;
const MAX_LIST_ENTRIES = 2000;
/**
 * A page of version 1 has 16 MiB of files, and one note with all of its own, whatever they take. They
 * aren't asked for where their ids are known, so this is for a vault that is not
 */
const MAX_OLD_PAGE_BYTES = 256 * MB;
/** A file of version 1 is as large as a request could be, and base64 */
const MAX_OLD_FILE_BYTES = 150 * MB;
/** What a server takes for one request by default, and so for one file */
export const MAX_FILE_BYTES = 100 * MB;

/** To the first byte of an answer that needs little work */
const SMALL_ANSWER_MS = 30_000;
/** To the first byte of any other answer, besides the time to send the request */
const BULK_ANSWER_MS = 2 * 60_000;
/** The slowest line that a request must get through on */
const SLOWEST_BYTES_PER_SECOND = 16 * KB;
/** The server stops waiting for a request after 15 minutes. Its answer to that tells more than a cut does */
const MAX_ANSWER_MS = 16 * 60_000;
/** While an answer comes in: a line without a byte for this long is dead */
const IDLE_MS = 60_000;
/** For all of an answer, so that a server can't hold a sync by a byte a minute. Enough for 56 MiB on the slowest line */
const MAX_REPLY_MS = 60 * 60_000;

// ---------------------------------------------------------------- Errors

/**
 * Why there is no answer. The first group are the server's own codes, the rest is told from its
 * status or from there being none.
 */
export type SealedSyncReason =
  | 'vault_changed' // ask for the vault again
  | 'key_changed' // ask for the vault again
  | 'move_in_progress'
  | 'move_lost'
  | 'copy_changed'
  | 'copy_incomplete'
  | 'update_required'
  | 'storage_quota_exceeded'
  | 'sealed_sync_off'
  | 'old_server' // it takes the key, but has no version 2
  | 'revoked' // it doesn't take the key
  | 'disabled' // the account is closed or not approved
  | 'too_large' // its answer to this very request
  | 'bad_request' // its answer to this very request
  | 'busy' // see retryAfterSeconds
  | 'timed_out' // what was sent may have been stored
  | 'server_error' // what was sent may have been stored
  | 'offline' // what was sent may have been stored
  | 'unreadable_reply' // what was sent may have been stored
  | 'reply_too_large' // more than this client reads. What was sent may have been stored
  | 'cannot_ask' // nothing was sent: a key that no header can hold, or an id that no address can
  | 'unexpected' // an answer that the protocol doesn't have
  | 'locked' // the app is, or was during the request
  | 'cancelled'; // the person stopped it. What was sent may have been stored

/** A kind and an id, as a server names what it holds. One from before sealed sync can have any text */
export interface HeldName {
  kind: string;
  id: string;
}

/** What a refusal says besides its reason */
export interface RefusalDetails {
  /** For `move_in_progress`: the device that moves the account, if it still has a name */
  device?: string | null;
  lastActivity?: string;
  /** For `copy_incomplete`: some of what the vault holds and the copy lacks */
  absent?: { items: HeldName[]; blobs: string[] };
}

export class SealedSyncError extends AppError {
  readonly reason: SealedSyncReason;
  readonly status?: number;
  readonly retryAfterSeconds?: number;
  /** Not in the message, as it has names in it */
  readonly details: RefusalDetails;

  // No cause: what JSON.parse and Headers throw quotes what they were given
  constructor(reason: SealedSyncReason, { status, retryAfterSeconds, details = {} }: { status?: number; retryAfterSeconds?: number; details?: RefusalDetails } = {}) {
    super(`Sealed sync failed: ${reason}`);
    this.name = 'SealedSyncError';
    this.reason = reason;
    this.status = status;
    this.retryAfterSeconds = retryAfterSeconds;
    this.details = details;
  }
}

const CODES: ReadonlySet<unknown> = new Set<SealedSyncReason>([
  'vault_changed', 'key_changed', 'move_in_progress', 'move_lost', 'copy_changed', 'copy_incomplete', 'update_required',
  'storage_quota_exceeded', 'sealed_sync_off',
]);

const STATUSES: ReadonlyMap<number, SealedSyncReason> = new Map([
  [400, 'bad_request'], [401, 'revoked'], [403, 'disabled'], [408, 'timed_out'], [413, 'too_large'], [426, 'update_required'],
  [429, 'busy'], [503, 'busy'], [507, 'storage_quota_exceeded'],
]);

const unreadable = () => new SealedSyncError('unreadable_reply');

// ---------------------------------------------------------------- Requests

/** A server and this device's key for it */
export interface SealedServer {
  endpoint: string;
  apiKey: string;
  /** Ends the request under way, and every later one */
  signal?: AbortSignal;
  /** This device has no vault yet that could be locked */
  isConnecting?: true;
}

/** What every request but the first names, so that the server can refuse one that is out of date */
export interface VaultRef {
  generation: number;
  keyId: string;
}

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE';
  path: string;
  body?: Uint8Array;
  bodyType?: string;
  ifMatch?: string;
  /** Of version 1, and read by a client that knows version 2 */
  isOld?: true;
  /** For a reply with a 200 or a 201. Any other is a refusal */
  maxBytes: number;
  answerMs: number;
}

interface Reply {
  status: number;
  retryAfterSeconds?: number;
  /** Undefined if it was longer than it may be */
  bytes?: Uint8Array;
}

const bulkAnswerMs = (bytes: number) =>
  Math.min(BULK_ANSWER_MS + (bytes / SLOWEST_BYTES_PER_SECOND) * 1000, MAX_ANSWER_MS);

/** Read no more of a body than the limit, whatever it says of its own length */
async function readUpTo(body: ReadableStream<Uint8Array> | null, limit: number, onChunk: () => void): Promise<Uint8Array | undefined> {
  if (!body) return new Uint8Array();
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  for (let part = await reader.read(); !part.done; part = await reader.read()) {
    onChunk();
    length += part.value.length;
    if (length > limit) {
      reader.cancel().catch(() => {}); // nobody waits for it
      return undefined;
    }
    chunks.push(part.value);
  }

  const bytes = new Uint8Array(length);
  let at = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, at);
    at += chunk.length;
  }
  return bytes;
}

/** One request and its whole reply, within its time and only while the app is unlocked */
async function send({ endpoint, apiKey, signal, isConnecting }: SealedServer, call: Call): Promise<Reply> {
  if (!isConnecting && keyManager.isLocked()) throw new SealedSyncError('locked');
  if (signal?.aborted) throw new SealedSyncError('cancelled');

  let request: { url: string; headers: Headers };
  try {
    const headers = new Headers({ Authorization: `Bearer ${apiKey}` });
    if (call.bodyType) headers.set('Content-Type', call.bodyType);
    if (call.ifMatch !== undefined) headers.set('If-Match', call.ifMatch);
    if (call.isOld) headers.set('Jottery-Format', '2');
    request = { url: `${normalizeEndpoint(endpoint)}${call.path}`, headers };
  } catch {
    throw new SealedSyncError('cannot_ask');
  }

  const controller = new AbortController();
  let cut: 'locked' | 'timed_out' | 'cancelled' | undefined;
  const end = (why: 'locked' | 'timed_out' | 'cancelled') => {
    cut ??= why;
    controller.abort();
  };
  const unsubscribe = keyManager.onLock(() => end('locked'));
  const cancel = () => end('cancelled');
  signal?.addEventListener('abort', cancel);
  let timer = setTimeout(end, call.answerMs, 'timed_out');
  let wholeReply: ReturnType<typeof setTimeout> | undefined;
  const stillComing = () => {
    clearTimeout(timer);
    timer = setTimeout(end, IDLE_MS, 'timed_out');
  };

  try {
    const response = await fetch(request.url, {
      method: call.method,
      headers: request.headers,
      body: call.body as BodyInit | undefined,
      signal: controller.signal,
    });
    stillComing();
    wholeReply = setTimeout(end, MAX_REPLY_MS, 'timed_out');
    const limit = response.status === 200 || response.status === 201 ? call.maxBytes : MAX_REFUSAL_BYTES;
    const bytes = await readUpTo(response.body, limit, stillComing);
    if (cut) throw new SealedSyncError(cut);
    return { status: response.status, retryAfterSeconds: retryAfterSeconds(response), bytes };
  } catch {
    throw new SealedSyncError(cut ?? 'offline');
  } finally {
    clearTimeout(timer);
    clearTimeout(wholeReply);
    unsubscribe();
    signal?.removeEventListener('abort', cancel);
  }
}

/** The whole of a reply that is needed. One that was cut off isn't one that makes no sense: raising a limit would help */
function bytesOf({ status, bytes }: Reply): Uint8Array {
  if (!bytes) throw new SealedSyncError('reply_too_large', { status });
  return bytes;
}

/** What a refusal means: by its code if it has one that this client knows, or else by its status */
function refusalOf({ status, retryAfterSeconds, bytes }: Reply): SealedSyncError {
  const said = asObject(parse(bytes)) ?? {};
  const { code } = said;
  const reason = CODES.has(code)
    ? code as SealedSyncReason
    : STATUSES.get(status) ?? (status >= 500 ? 'server_error' : 'unexpected');
  return new SealedSyncError(reason, { status, retryAfterSeconds, details: detailsOf(said) });
}

function detailsOf({ code, device, lastActivity, absent }: Fields): RefusalDetails {
  if (code === 'move_in_progress') {
    return { ...((device === null || typeof device === 'string') && { device }), ...(isPlainText(lastActivity) && { lastActivity }) };
  }
  const { items, blobs } = asObject(absent) ?? {};
  // One that can't be read is as good as none: what the copy lacks is then looked for again
  return code === 'copy_incomplete' && isListOf(items, isHeldName) && isListOf(blobs, isText) && items.length + blobs.length > 0
    ? { absent: { items: items.map(({ kind, id }) => ({ kind, id })), blobs } }
    : {};
}

/**
 * Whether a key that version 2 didn't take is still good. A server from before version 2 answers
 * 401 there whatever the key is.
 */
async function oldServerOrRefusal(server: SealedServer): Promise<SealedSyncError> {
  const reply = await send(server, {
    method: 'GET', path: '/api/v1/sync/status', maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: SMALL_ANSWER_MS,
  });
  if (reply.status !== 200) {
    const refusal = refusalOf(reply);
    // Those would be taken for the answer to what was asked first
    return refusal.reason === 'bad_request' || refusal.reason === 'too_large'
      ? new SealedSyncError('unexpected', { status: reply.status })
      : refusal;
  }
  return typeof asObject(parse(bytesOf(reply)))?.clientId === 'string' ? new SealedSyncError('old_server') : unreadable();
}

/** A reply with one of the statuses that the route has for success, and 404 where that is an answer */
async function ask(server: SealedServer, call: Call, expected: number[]): Promise<Reply> {
  const reply = await send(server, call);
  if (expected.includes(reply.status)) return reply;
  if (reply.status === 401 || reply.status === 404) throw await oldServerOrRefusal(server);
  throw refusalOf(reply);
}

const jsonCall = (method: 'POST' | 'PUT', path: string, value: unknown): Call => {
  const body = new TextEncoder().encode(JSON.stringify(value));
  return {
    method, path, body, bodyType: 'application/json', maxBytes: MAX_ITEMS_REPLY_BYTES, answerMs: bulkAnswerMs(body.length),
  };
};

/** Every part of an id is escaped, "/" and "%" too. A URL drops "." and ".." even then, so those can't be asked for */
function pathOf(route: string, id: string, { generation, keyId }: VaultRef): string {
  if (!isId(id) || id === '.' || id === '..') throw new SealedSyncError('cannot_ask');
  return `/api/v2/${route}/${encodeURIComponent(id)}?generation=${generation}&keyId=${encodeURIComponent(keyId)}`;
}

// ---------------------------------------------------------------- Checks of what a server says

type Fields = Record<string, unknown>;

const [QUOTE, BACKSLASH, COMMA] = [0x22, 0x5c, 0x2c];
const [OPEN_LIST, OPEN_OBJECT, CLOSE_LIST, CLOSE_OBJECT] = [0x5b, 0x7b, 0x5d, 0x7d];

/** Where the text that starts after `from` ends, or the end of the bytes if it doesn't */
function endOfText(bytes: Uint8Array, from: number): number {
  for (let end = bytes.indexOf(QUOTE, from); end !== -1; end = bytes.indexOf(QUOTE, end + 1)) {
    let escapes = 0;
    while (end - escapes > from && bytes[end - escapes - 1] === BACKSLASH) escapes++;
    if (escapes % 2 === 0) return end;
  }
  return bytes.length;
}

/** Whether JSON holds no more, and no deeper, than a reply can. Of what isn't JSON it says nothing */
function isWithinReason(bytes: Uint8Array): boolean {
  let depth = 0;
  let values = 1; // each comma and each bracket can bring one more
  for (let at = 0; at < bytes.length; at++) {
    const byte = bytes[at];
    if (byte === QUOTE) {
      at = endOfText(bytes, at + 1);
    } else if (byte === COMMA) {
      values++;
    } else if (byte === OPEN_LIST || byte === OPEN_OBJECT) {
      values++;
      depth++;
    } else if (byte === CLOSE_LIST || byte === CLOSE_OBJECT) {
      depth--;
    }
    if (values > MAX_JSON_VALUES || depth > MAX_JSON_DEPTH) return false;
  }
  return true;
}

function parse(bytes: Uint8Array | undefined): unknown {
  if (!bytes || !isWithinReason(bytes)) return undefined;
  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes));
  } catch {
    return undefined;
  }
}

const asObject = (value: unknown): Fields | undefined =>
  typeof value === 'object' && value !== null && !Array.isArray(value) ? value as Fields : undefined;

const utf8Length = (text: string) => new TextEncoder().encode(text).length;
/** Without control characters, and with nothing that UTF-8 can't hold. Its length comes first, as a reply can be one long text */
const isPlainText = (value: unknown, maxLength = 200): value is string =>
  typeof value === 'string' && value.length <= maxLength && /^[^\p{Cc}\p{Cs}]+$/u.test(value);
/** A time that is given back as it came, so it has to fit in a header */
const isKeyTime = (value: unknown): value is string => isPlainText(value) && /^[!-~]([ -~]*[!-~])?$/.test(value);
const isId = (value: unknown): value is string => isPlainText(value, MAX_ID_BYTES) && utf8Length(value) <= MAX_ID_BYTES;
const isKind = (value: unknown): value is string => typeof value === 'string' && /^[a-z]{1,20}$/.test(value);
/** The form of a rev, and of a key's id */
const isTag = (value: unknown): value is string => typeof value === 'string' && /^[A-Za-z0-9_-]{22}$/.test(value);
const isCount = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const isListOf = <T>(value: unknown, isOne: (entry: unknown) => entry is T): value is T[] => Array.isArray(value) && value.every(isOne);

/** Only what an encoder writes. atob also takes whitespace, and an end without its padding or with spare bits set */
function fromStrictBase64(text: string): Uint8Array | undefined {
  if (/\s/.test(text)) return undefined;
  try {
    const bytes = base64ToUint8Array(text);
    const lastBytes = bytes.length % 3 || 3;
    return arrayBufferToBase64(bytes.subarray(-lastBytes)) === text.slice(-4) ? bytes : undefined;
  } catch {
    return undefined;
  }
}

const isText = (value: unknown): value is string => typeof value === 'string';
const isHeldName = (value: unknown): value is HeldName => {
  const { kind, id } = asObject(value) ?? {};
  return isKind(kind) && isText(id);
};

/** An item that has every field, each of its type. What it says may still be untrue */
function readItem(value: unknown): SealedItem | undefined {
  const { kind, id, noteId, rev, ancestors, blobs, gone, data } = asObject(value) ?? {};
  if (!isKind(kind) || !isId(id) || !isTag(rev) || !isListOf(ancestors, isTag) || !isListOf(blobs, isId)) return undefined;
  if (typeof gone !== 'boolean' || typeof data !== 'string' || !(noteId === null || isId(noteId))) return undefined;
  if (kind === 'version' && (noteId === null || gone)) return undefined;
  const bytes = fromStrictBase64(data);
  return bytes && bytes.length >= MIN_SEALED_BYTES ? { kind, id, noteId, rev, ancestors, blobs, gone, data: bytes } : undefined;
}

// ---------------------------------------------------------------- The vault

export interface VaultMove {
  /** The name of the device that moves the account, if it still has one */
  device: string | null;
  startedAt: string;
  lastActivity: string;
  mine: boolean;
}

export type Vault = {
  /** Which copy of the account the server uses */
  generation: number;
  move: VaultMove | null;
  /** Whether the server's administrator lets accounts move */
  sealedSync: boolean;
} & (
  | { state: 'ready'; keyId: string; wrappedKey: string; keyUpdatedAt: string }
  | { state: 'empty' | 'legacy'; keyId: null; wrappedKey: null; keyUpdatedAt: null }
);

function readMove(value: unknown): VaultMove | undefined {
  const { device, startedAt, lastActivity, mine } = asObject(value) ?? {};
  return (device === null || typeof device === 'string') && isPlainText(startedAt) && isPlainText(lastActivity) && typeof mine === 'boolean'
    ? { device, startedAt, lastActivity, mine }
    : undefined;
}

function readVault(value: unknown): Vault | undefined {
  const { state, generation, keyId, wrappedKey, keyUpdatedAt, move: givenMove, sealedSync } = asObject(value) ?? {};
  const move = givenMove === null ? null : readMove(givenMove);
  if (!isCount(generation) || move === undefined || typeof sealedSync !== 'boolean') return undefined;
  if (state === 'ready') {
    return generation > 0 && isTag(keyId) && isKeyTime(keyUpdatedAt)
      && typeof wrappedKey === 'string' && wrappedKey !== '' && utf8Length(wrappedKey) <= MAX_WRAPPED_KEY_BYTES
      ? { state, generation, keyId, wrappedKey, keyUpdatedAt, move, sealedSync }
      : undefined;
  }
  return (state === 'empty' || state === 'legacy') && keyId === null && wrappedKey === null && keyUpdatedAt === null
    ? { state, generation, keyId, wrappedKey, keyUpdatedAt, move, sealedSync }
    : undefined;
}

export async function getVault(server: SealedServer): Promise<Vault> {
  const reply = await ask(server, {
    method: 'GET', path: '/api/v2/vault', maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: SMALL_ANSWER_MS,
  }, [200]);
  const vault = readVault(parse(bytesOf(reply)));
  if (!vault) throw unreadable();
  return vault;
}

/**
 * What a write of the wrapped key may replace: nothing, as there is no key yet, any wrapping of
 * this very key, or only the one that had this time.
 */
export type KeyCondition = { replace: boolean } | { ifUpdatedAt: string };

/** Store the account's first key, or another wrapping of the key that it has. A reply that is lost can be told from the vault */
export async function putVaultKey(
  server: SealedServer, { generation, keyId, wrappedKey }: VaultRef & { wrappedKey: string }, condition: KeyCondition
): Promise<{ generation: number; keyUpdatedAt: string }> {
  const ifMatch = 'ifUpdatedAt' in condition ? condition.ifUpdatedAt : undefined;
  const reply = await ask(server, {
    ...jsonCall('PUT', '/api/v2/vault/key', { generation, keyId, wrappedKey, ...('replace' in condition && { replace: condition.replace }) }),
    ifMatch, maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: SMALL_ANSWER_MS,
  }, [200]);
  const { generation: stored, keyUpdatedAt } = asObject(parse(bytesOf(reply))) ?? {};
  if (stored !== generation || !isKeyTime(keyUpdatedAt)) throw unreadable();
  return { generation, keyUpdatedAt };
}

// ---------------------------------------------------------------- Push

export interface RejectedItem {
  item: SealedItem;
  /** The server's copy. Absent if the reply had no room for it: ask for the item, or push it by itself */
  head?: SealedItem;
  /** The version that both were built on, if the server has it */
  ancestor?: SealedItem;
  /** The server gave a copy, but not one that can be read */
  isUnreadable?: true;
}

export interface RefusedItem {
  item: SealedItem;
  /** The server doesn't take it even by itself */
  reason: 'too_large' | 'bad_request';
}

/** What one request did. Every item that is pushed is in one of the lists of one outcome, once for each time it was given */
export interface PushOutcome {
  /** With the state the server has now, which for a version can be another than was sent */
  accepted: { item: SealedItem; rev: string }[];
  rejected: RejectedItem[];
  /** Versions of a note that wasn't accepted, or that the server doesn't have */
  skipped: SealedItem[];
  refused: RefusedItem[];
  /** Files that the accepted items name and the server doesn't have, up to MAX_MISSING_BLOBS */
  missingBlobs: string[];
}

const nameOf = ({ kind, id }: { kind: string; id: string }) => `${kind} ${id}`; // a kind has no space

/** How large an item is for the server's limits (counted_size in server/src/db/items.rs) */
export function countedSize({ kind, id, ancestors, blobs, gone, data }: SealedItem): number {
  const listed = ancestors.length === 0 ? 2 : 25 * ancestors.length + 1; // as JSON
  const owner = 36 + utf8Length(kind) + utf8Length(id); // the id of an account is a UUID
  const links = gone ? [] : [...new Set(blobs)].map(blob => 2 * (owner + utf8Length(blob)));
  return data.length + listed + links.reduce((sum, link) => sum + link, 0);
}

const totalSize = (items: SealedItem[]) => items.reduce((sum, item) => sum + countedSize(item), 0);

/** Each note with its versions after it, in the order in which either came first */
function groupByNote(items: SealedItem[]): SealedItem[][] {
  const groups = new Map<string, SealedItem[]>();
  for (const item of items) {
    const name = item.kind === 'version' ? nameOf({ kind: 'note', id: item.noteId ?? '' }) : nameOf(item);
    const group = groups.get(name);
    if (group) group.push(item);
    else groups.set(name, [item]);
  }
  return [...groups.values()].map(group => [
    ...group.filter(({ kind }) => kind !== 'version'), ...group.filter(({ kind }) => kind === 'version'),
  ]);
}

/** Take the items of the next request off the groups: whole ones where they fit, and always at least one item */
function takeBatch(groups: SealedItem[][], limit: number): SealedItem[] {
  const batch: SealedItem[] = [];
  const names = new Set<string>();
  let size = 0;
  /** If a request that has these already can hold more of them. It can't name an item twice */
  const fits = (more: SealedItem[], before = { count: batch.length, size, names }) =>
    before.count + more.length <= MAX_PUSH_ITEMS
    && before.size + totalSize(more) <= limit
    && new Set(more.map(nameOf)).size === more.length
    && !more.some(item => before.names.has(nameOf(item)));
  const add = (more: SealedItem[]) => {
    batch.push(...more);
    more.forEach(item => names.add(nameOf(item)));
    size += totalSize(more);
  };

  while (groups.length > 0) {
    const [group] = groups;
    if (fits(group)) {
      add(group);
      groups.shift();
      continue;
    }
    // Leave it whole for a request of its own, if one can hold it
    if (batch.length > 0 && fits(group, { count: 0, size: 0, names: new Set() })) break;
    let taken = 0;
    while (taken < group.length && (batch.length === 0 || fits([group[taken]]))) add([group[taken++]]);
    if (taken === group.length) groups.shift();
    else groups[0] = group.slice(taken);
    break;
  }
  return batch;
}

function readRejected(item: SealedItem, { head: givenHead, ancestor: givenAncestor }: Fields): RejectedItem {
  if (givenHead === null || givenHead === undefined) return { item };
  const head = readItem(givenHead);
  if (!head || nameOf(head) !== nameOf(item)) return { item, isUnreadable: true };
  // Without an ancestor a conflict can still be settled, so one that is no good is none
  const ancestor = readItem(givenAncestor);
  return ancestor?.kind === 'version' && ancestor.noteId === item.id ? { item, head, ancestor } : { item, head };
}

/** What became of the items, if the reply says it of each of them once and of no others */
function readPushReply(value: unknown, items: SealedItem[]): PushOutcome | undefined {
  const { accepted, rejected, skipped, missingBlobs } = asObject(value) ?? {};
  if (!Array.isArray(accepted) || !Array.isArray(rejected) || !Array.isArray(skipped)) return undefined;
  if (!isListOf(missingBlobs, isId) || missingBlobs.length > MAX_MISSING_BLOBS) return undefined;

  const left = new Map(items.map(item => [nameOf(item), item]));
  /** The item that an entry is about, each only once */
  const take = (entry: unknown): SealedItem | undefined => {
    const { kind, id } = asObject(entry) ?? {};
    if (!isKind(kind) || !isId(id)) return undefined;
    const item = left.get(nameOf({ kind, id }));
    left.delete(nameOf({ kind, id }));
    return item;
  };

  const outcome: PushOutcome = { accepted: [], rejected: [], skipped: [], refused: [], missingBlobs };
  for (const entry of accepted) {
    const item = take(entry);
    const rev = asObject(entry)?.rev;
    if (!item || !isTag(rev) || (item.kind !== 'version' && rev !== item.rev)) return undefined;
    outcome.accepted.push({ item, rev });
  }
  for (const entry of rejected) {
    const item = take(entry);
    if (!item || item.kind === 'version') return undefined;
    outcome.rejected.push(readRejected(item, entry as Fields));
  }
  for (const entry of skipped) {
    const item = take(entry);
    if (item?.kind !== 'version') return undefined;
    outcome.skipped.push(item);
  }
  return left.size === 0 ? outcome : undefined;
}

/**
 * Push any number of items, in as many requests as that takes, and give what each request did
 * as soon as it is answered. Whoever stops asking for more stops the pushing.
 *
 * A note goes in one request with its versions where they fit. Requests that the server finds
 * too large or bad are cut smaller, down to the item it is about. Any other failure is thrown, one
 * of this device's own too, as it says nothing of an item. What was given before it is done, and
 * the request that failed may be too.
 */
export async function* pushItems(server: SealedServer, vault: VaultRef, items: SealedItem[]): AsyncGenerator<PushOutcome, void, undefined> {
  const { generation, keyId } = vault;
  const groups = groupByNote(items);
  /** Of requests that had a bad item in them, the next one last */
  const halves: SealedItem[][] = [];
  let limit = SYNC_PUSH_MAX_BYTES;

  while (halves.length > 0 || groups.length > 0) {
    const batch = halves.pop() ?? takeBatch(groups, limit);
    try {
      const sent = batch.map(({ kind, id, noteId, rev, ancestors, blobs, gone, data }) => ({
        kind, id, noteId, rev, ancestors, blobs, gone, data: arrayBufferToBase64(data),
      }));
      const reply = await ask(server, jsonCall('POST', '/api/v2/sync/push', { generation, keyId, items: sent }), [200]);
      const outcome = readPushReply(parse(bytesOf(reply)), batch);
      if (!outcome) throw unreadable();
      yield outcome;
    } catch (error) {
      const reason = error instanceof SealedSyncError ? error.reason : undefined;
      if (reason !== 'too_large' && reason !== 'bad_request') throw error;
      if (batch.length === 1) {
        yield { accepted: [], rejected: [], skipped: [], refused: [{ item: batch[0], reason }], missingBlobs: [] };
      } else if (reason === 'too_large') {
        // This server takes less than it was sent, so the rest is cut smaller too
        limit = Math.floor(totalSize(batch) / 2);
        groups.unshift(...groupByNote(batch));
      } else {
        const middle = Math.ceil(batch.length / 2);
        halves.push(batch.slice(middle), batch.slice(0, middle));
      }
    }
  }
}

// ---------------------------------------------------------------- Pull

export interface SealedPage {
  items: SealedItem[];
  /** Entries that are no items, with as much of their names as could be read. They don't cost the rest of the page */
  unreadable: { kind?: string; id?: string; rev?: string; noteId?: string }[];
  nextCursor: string;
  hasMore: boolean;
  /** How many items are after this page */
  remaining: number;
  /** How many wait in the inbox, which is read by version 1 */
  inboxCount: number;
}

function readPage(value: unknown, cursor: string, limit: number): SealedPage | undefined {
  const { items: entries, nextCursor, hasMore, remaining, inboxCount } = asObject(value) ?? {};
  if (!Array.isArray(entries) || entries.length > limit) return undefined;
  if (!isPlainText(nextCursor, MAX_CURSOR_LENGTH)) return undefined;
  if (typeof hasMore !== 'boolean' || !isCount(remaining) || remaining > MAX_REMAINING || !isCount(inboxCount)) return undefined;
  // It would be pulled for ever
  if (hasMore && (entries.length === 0 || nextCursor === cursor)) return undefined;

  const page: SealedPage = { items: [], unreadable: [], nextCursor, hasMore, remaining, inboxCount };
  for (const entry of entries) {
    const item = readItem(entry);
    if (item) {
      page.items.push(item);
      continue;
    }
    const { kind, id, rev, noteId } = asObject(entry) ?? {};
    page.unreadable.push({ ...(isKind(kind) && { kind }), ...(isId(id) && { id }), ...(isTag(rev) && { rev }), ...(isId(noteId) && { noteId }) });
  }
  return page;
}

/** One page of what changed after a cursor, which is empty for everything */
export async function pullItems(
  server: SealedServer,
  { generation, keyId }: VaultRef,
  cursor: string,
  limit = SYNC_PULL_BATCH_SIZE
): Promise<SealedPage> {
  const reply = await ask(server, jsonCall('POST', '/api/v2/sync/pull', { generation, keyId, cursor, limit }), [200]);
  const page = readPage(parse(bytesOf(reply)), cursor, limit);
  if (!page) throw unreadable();
  return page;
}

// ---------------------------------------------------------------- One item, and files

/** The server's copy of an item, or null if it has none */
export async function getItem(server: SealedServer, vault: VaultRef, kind: string, id: string): Promise<SealedItem | null> {
  if (!isKind(kind)) throw new SealedSyncError('cannot_ask');
  const reply = await ask(server, {
    method: 'GET', path: pathOf(`items/${kind}`, id, vault), maxBytes: MAX_ITEMS_REPLY_BYTES, answerMs: BULK_ANSWER_MS,
  }, [200, 404]);
  if (reply.status === 404) return null;
  const item = readItem(parse(bytesOf(reply)));
  if (!item || nameOf(item) !== nameOf({ kind, id })) throw unreadable();
  return item;
}

/** Send a file as sealFile gives it. `held`: the server had one under this id, and kept that */
export async function putBlob(server: SealedServer, vault: VaultRef, id: string, sealed: Uint8Array): Promise<'stored' | 'held'> {
  const { status } = await ask(server, {
    method: 'PUT', path: pathOf('blobs', id, vault), body: sealed, bodyType: 'application/octet-stream',
    maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: bulkAnswerMs(sealed.length),
  }, [200, 201]);
  return status === 201 ? 'stored' : 'held';
}

/** A file to open with fileFrom, or null if the server has none */
export async function getBlob(server: SealedServer, vault: VaultRef, id: string): Promise<Uint8Array | null> {
  const reply = await ask(server, {
    method: 'GET', path: pathOf('blobs', id, vault), maxBytes: MAX_FILE_BYTES, answerMs: BULK_ANSWER_MS,
  }, [200, 404]);
  if (reply.status === 404) return null;
  const bytes = bytesOf(reply);
  if (bytes.length < MIN_SEALED_BYTES) throw unreadable();
  return bytes;
}

// ---------------------------------------------------------------- Moving an account

export interface StartedMove {
  moveId: string;
  /** That the new copy will have, and that its key is wrapped for */
  generation: number;
}

function readStarted({ moveId, generation }: Fields): StartedMove | undefined {
  return isPlainText(moveId) && isCount(generation) && generation > 0 ? { moveId, generation } : undefined;
}

/**
 * Start a move, or get the one again that this device has.
 * @param takeOver - End another device's, if nothing has been heard of it for a quarter of an hour
 */
export async function startMove(server: SealedServer, takeOver: boolean): Promise<StartedMove> {
  const reply = await ask(server, { ...jsonCall('POST', '/api/v2/vault/next', { takeOver }), maxBytes: MAX_SMALL_REPLY_BYTES }, [201]);
  const started = readStarted(asObject(parse(bytesOf(reply))) ?? {});
  if (!started) throw unreadable();
  return started;
}

export interface MoveList extends StartedMove {
  items: { kind: string; id: string; rev: string }[];
  blobs: string[];
  /** For the next page. Null on the last */
  after: string | null;
}

const isListed = (value: unknown): value is MoveList['items'][number] => {
  const { kind, id, rev } = asObject(value) ?? {};
  return isKind(kind) && isId(id) && isTag(rev);
};

/** A page of what has arrived in the new copy, or null if this device has no move */
export async function listMove(server: SealedServer, after?: string): Promise<MoveList | null> {
  const reply = await ask(server, {
    method: 'GET', path: `/api/v2/vault/next${after === undefined ? '' : `?after=${encodeURIComponent(after)}`}`,
    maxBytes: MAX_LIST_REPLY_BYTES, answerMs: BULK_ANSWER_MS,
  }, [200, 404]);
  if (reply.status === 404) return null;
  const said = asObject(parse(bytesOf(reply))) ?? {};
  const started = readStarted(said);
  const { items, blobs, after: next } = said;
  if (!started || !isListOf(items, isListed) || !isListOf(blobs, isId) || items.length + blobs.length > MAX_LIST_ENTRIES) throw unreadable();
  if (next === null) return { ...started, items, blobs, after: null };
  // It would be read for ever
  if (!isPlainText(next, MAX_CURSOR_LENGTH) || next === after || items.length + blobs.length === 0) throw unreadable();
  return { ...started, items, blobs, after: next };
}

/**
 * Send items to the new copy, in as many requests as that takes. Each replaces what is there.
 * @param onTaken - Told after each request what the server has taken
 * @returns Those that it doesn't take even by themselves
 */
export async function putMoveItems(
  server: SealedServer, moveId: string, items: SealedItem[], onTaken: (items: SealedItem[]) => void = () => {}
): Promise<RefusedItem[]> {
  const refused: RefusedItem[] = [];
  const groups = groupByNote(items);
  /** The next one last */
  const halves: SealedItem[][] = [];
  while (halves.length > 0 || groups.length > 0) {
    const batch = halves.pop() ?? takeBatch(groups, SYNC_PUSH_MAX_BYTES);
    const sent = batch.map(({ data, ...item }) => ({ ...item, data: arrayBufferToBase64(data) }));
    try {
      await ask(server, { ...jsonCall('PUT', '/api/v2/vault/next/items', { moveId, items: sent }), maxBytes: MAX_SMALL_REPLY_BYTES }, [204]);
      onTaken(batch);
    } catch (error) {
      const reason = error instanceof SealedSyncError ? error.reason : undefined;
      if (reason !== 'too_large' && reason !== 'bad_request') throw error;
      const middle = Math.ceil(batch.length / 2);
      if (batch.length === 1) refused.push({ item: batch[0], reason });
      else halves.push(batch.slice(middle), batch.slice(0, middle));
    }
  }
  return refused;
}

/** Send a file to the new copy. One that has it already keeps that */
export async function putMoveBlob(server: SealedServer, moveId: string, id: string, sealed: Uint8Array): Promise<void> {
  if (!isId(id) || id === '.' || id === '..') throw new SealedSyncError('cannot_ask');
  await ask(server, {
    method: 'PUT', path: `/api/v2/vault/next/blobs/${encodeURIComponent(id)}?moveId=${encodeURIComponent(moveId)}`, body: sealed,
    bodyType: 'application/octet-stream', maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: bulkAnswerMs(sealed.length),
  }, [200, 201]);
}

export interface MoveCommit {
  moveId: string;
  keyId: string;
  wrappedKey: string;
  /** The time of the wrapped key that is replaced, or null if the account has none */
  keyUpdatedAt: string | null;
  /** How many the new copy holds */
  items: number;
  blobs: number;
  readUpTo: string;
  leftBehind: { items: HeldName[]; blobs: string[] };
}

/** Switch the account to the new copy. Sent again after it was, it says the same */
export async function commitMove(server: SealedServer, commit: MoveCommit): Promise<{ generation: number; keyUpdatedAt: string }> {
  const call = jsonCall('POST', '/api/v2/vault/next/commit', commit);
  const reply = await ask(server, { ...call, maxBytes: MAX_SMALL_REPLY_BYTES }, [200]);
  const { generation, keyUpdatedAt } = asObject(parse(bytesOf(reply))) ?? {};
  if (!isCount(generation) || !isKeyTime(keyUpdatedAt)) throw unreadable();
  return { generation, keyUpdatedAt };
}

/** End a move, and delete its copy */
export async function endMove(server: SealedServer, moveId: string): Promise<void> {
  await ask(server, {
    method: 'DELETE', path: `/api/v2/vault/next?moveId=${encodeURIComponent(moveId)}`, maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: BULK_ANSWER_MS,
  }, [204]);
}

// ---------------------------------------------------------------- An account from before sealed sync

/** The account's key as version 1 has it */
export interface OldWrappedKey {
  blob: string;
  kdfVersion: number;
  kdfIterations: number;
  updatedAt: string;
}

/** Null if the account has none */
export async function getOldWrappedKey(server: SealedServer): Promise<OldWrappedKey | null> {
  const reply = await ask(server, {
    method: 'GET', path: '/api/v1/auth/wrapped-key', isOld: true, maxBytes: MAX_SMALL_REPLY_BYTES, answerMs: SMALL_ANSWER_MS,
  }, [200, 404]);
  if (reply.status === 404) return null;
  const { blob, kdfVersion, kdfIterations, updatedAt } = asObject(parse(bytesOf(reply))) ?? {};
  if (typeof blob !== 'string' || typeof kdfVersion !== 'number' || typeof kdfIterations !== 'number' || !isPlainText(updatedAt)) throw unreadable();
  return { blob, kdfVersion, kdfIterations, updatedAt };
}

/** A page of changes of every kind, each entry as the server sent it */
export interface OldPage {
  notes: unknown[];
  versions: unknown[];
  savedSearches: unknown[];
  deletions: unknown[];
  nextCursor: string;
  hasMore: boolean;
  /** How many notes there are from where this page starts. Of the rest the server doesn't say */
  totalCount?: number;
}

/**
 * One page of what changed after a cursor, which is empty for everything.
 * @param knownFiles - Ids of files that the page needn't bring. They are all asked for one by one,
 * so those that it brings are for nothing
 */
export async function pullOldPage(server: SealedServer, cursor: string, knownFiles: string[], limit = SYNC_PULL_BATCH_SIZE): Promise<OldPage> {
  const call = jsonCall('POST', '/api/v1/sync/pull', { cursor, limit, knownNoteIds: [], knownAttachmentIds: knownFiles });
  const reply = await ask(server, { ...call, isOld: true, maxBytes: MAX_OLD_PAGE_BYTES }, [200]);
  const { notes, versions, savedSearches, deletions, nextCursor, hasMore, totalCount } = asObject(parse(bytesOf(reply))) ?? {};
  if (!Array.isArray(notes) || !Array.isArray(versions) || !Array.isArray(savedSearches) || !Array.isArray(deletions)) throw unreadable();
  if (!isPlainText(nextCursor, MAX_CURSOR_LENGTH) || typeof hasMore !== 'boolean' || (hasMore && nextCursor === cursor)) throw unreadable();
  return { notes, versions, savedSearches, deletions, nextCursor, hasMore, ...(isCount(totalCount) && { totalCount }) };
}

/** A file as version 1 has it: encrypted, as text in JSON. Null if the server has none */
export async function getOldBlob(server: SealedServer, id: string): Promise<Uint8Array | null> {
  if (!isId(id) || id === '.' || id === '..') throw new SealedSyncError('cannot_ask');
  const reply = await ask(server, {
    method: 'GET', path: `/api/v1/sync/attachments/${encodeURIComponent(id)}`, isOld: true, maxBytes: MAX_OLD_FILE_BYTES, answerMs: BULK_ANSWER_MS,
  }, [200, 404]);
  if (reply.status === 404) return null;
  const { data } = asObject(parse(bytesOf(reply))) ?? {};
  if (typeof data !== 'string') throw unreadable();
  try {
    return base64ToUint8Array(data);
  } catch {
    throw unreadable();
  }
}
