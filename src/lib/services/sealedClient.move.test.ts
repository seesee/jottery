// @vitest-environment node
/** The routes of a move, and those of version 1 that it reads an old account with: what is sent, and what is taken for an answer */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SealedItem } from '../types';
import { LOCAL_KEY } from '../../test/secrets';
import { keyManager } from './keyManager';
import {
  commitMove, endMove, getOldBlob, getOldWrappedKey, listMove, pullOldPage, putMoveBlob, putMoveItems, SealedSyncError, startMove, type MoveCommit, type SealedServer,
} from './sealedClient';

const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const REV = (n: number) => String(n).padStart(22, '0');
const SERVER: SealedServer = { endpoint: 'https://sync.example.com/', apiKey: 'made-up' };
const item = (n: number, over: Partial<SealedItem> = {}): SealedItem =>
  ({ kind: 'note', id: ID(n), noteId: null, rev: REV(n), ancestors: [], blobs: [], gone: false, data: new Uint8Array(29), ...over });
const COMMIT: MoveCommit = { moveId: 'm', keyId: REV(7), wrappedKey: 'w', keyUpdatedAt: null, items: 1, blobs: 0, readUpTo: '3', leftBehind: { items: [], blobs: [] } };

type Answer = Response | ((init: RequestInit) => Response | Promise<Response>);
let asked: { method: string; url: string; headers: Headers; body: unknown; signal: AbortSignal }[];
/** Answer each request in turn */
function script(...answers: Answer[]): void {
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    const { body } = init;
    const isJson = new Headers(init.headers).get('Content-Type') === 'application/json';
    asked.push({ method: init.method!, url, headers: new Headers(init.headers), body: isJson ? JSON.parse(new TextDecoder().decode(body as Uint8Array)) : body, signal: init.signal! });
    const answer = answers.shift();
    if (!answer) throw new Error('not expected');
    return typeof answer === 'function' ? answer(init) : answer;
  });
}
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const empty = (status: number) => new Response(null, { status });
const lines = () => asked.map(({ method, url }) => `${method} ${url.replace('https://sync.example.com', '')}`);

beforeEach(async () => {
  asked = [];
  const key = await crypto.subtle.importKey('raw', LOCAL_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: LOCAL_KEY.slice(), derivedAt: 1 });
});
afterEach(() => { vi.unstubAllGlobals(); keyManager.clearMasterKey(); });

async function failure(promise: Promise<unknown>): Promise<SealedSyncError> {
  const error = await promise.then(() => { throw new Error('did not fail'); }, (reason: unknown) => reason);
  expect(error).toBeInstanceOf(SealedSyncError);
  return error as SealedSyncError;
}

it('asks for everything by its address, and in the protocol\'s words', async () => {
  const started = { moveId: 'm/1', generation: 2 };
  script(
    json(started, 201), json({ ...started, items: [], blobs: [], after: null }), json({ ...started, items: [], blobs: [], after: null }), empty(204), empty(201), empty(200),
    json({ generation: 2, keyUpdatedAt: 'now' }), empty(204),
  );
  expect(await startMove(SERVER, true)).toEqual(started);
  expect(await listMove(SERVER)).toEqual({ ...started, items: [], blobs: [], after: null });
  await listMove(SERVER, 'a+b');
  const taken: SealedItem[] = [];
  expect(await putMoveItems(SERVER, 'm/1', [item(1)], items => taken.push(...items))).toEqual([]);
  expect(taken).toEqual([item(1)]);
  await putMoveBlob(SERVER, 'm/1', 'a b', new Uint8Array(29));
  await putMoveBlob(SERVER, 'm/1', 'a b', new Uint8Array(29));
  expect(await commitMove(SERVER, COMMIT)).toEqual({ generation: 2, keyUpdatedAt: 'now' });
  await endMove(SERVER, 'm/1');
  expect(lines()).toEqual([
    'POST /api/v2/vault/next', 'GET /api/v2/vault/next', 'GET /api/v2/vault/next?after=a%2Bb', 'PUT /api/v2/vault/next/items',
    'PUT /api/v2/vault/next/blobs/a%20b?moveId=m%2F1', 'PUT /api/v2/vault/next/blobs/a%20b?moveId=m%2F1', 'POST /api/v2/vault/next/commit',
    'DELETE /api/v2/vault/next?moveId=m%2F1',
  ]);
  expect(asked[0].body).toEqual({ takeOver: true });
  expect(asked[3].body).toEqual({ moveId: 'm/1', items: [{ ...item(1), data: btoa('\0'.repeat(29)) }] });
  expect(asked[6].body).toEqual(COMMIT);
  expect(asked.every(({ headers }) => !headers.has('Jottery-Format'))).toBe(true);
});

it('reads an account of version 1 as one that knows version 2', async () => {
  const key = { blob: 'b', kdfVersion: 1, kdfIterations: 2, updatedAt: 'then' };
  const page = { notes: [1], versions: [2], savedSearches: [3], deletions: [4], nextCursor: '9', hasMore: true, totalCount: 5 };
  script(json({ ...key, more: 1 }), empty(404), json({ ...page, attachments: [] }), json({ id: 'f', data: btoa('abc') }), empty(404));
  expect(await getOldWrappedKey(SERVER)).toEqual(key);
  expect(await getOldWrappedKey(SERVER)).toBeNull();
  expect(await pullOldPage(SERVER, '4', ['f'])).toEqual(page);
  expect(await getOldBlob(SERVER, 'f/1')).toEqual(new TextEncoder().encode('abc'));
  expect(await getOldBlob(SERVER, 'f/1')).toBeNull();
  expect(lines()).toEqual([
    'GET /api/v1/auth/wrapped-key', 'GET /api/v1/auth/wrapped-key', 'POST /api/v1/sync/pull', 'GET /api/v1/sync/attachments/f%2F1', 'GET /api/v1/sync/attachments/f%2F1',
  ]);
  expect(asked[2].body).toEqual({ cursor: '4', limit: 100, knownNoteIds: [], knownAttachmentIds: ['f'] });
  expect(asked.map(({ headers }) => headers.get('Jottery-Format'))).toEqual(['2', '2', '2', '2', '2']);
});

it.each<[string, () => Promise<unknown>, Response[]]>([
  ['a start', () => startMove(SERVER, false), [json({ moveId: 'm', generation: 0 }, 201), json({ moveId: '', generation: 1 }, 201), json({ generation: 1 }, 201), json([], 201)]],
  ['a list', () => listMove(SERVER, 'x'), [
    { after: undefined }, { after: 'x', blobs: ['f'] }, { after: 'y' }, { items: [{ kind: 'note', id: 'a', rev: 'short' }] }, { items: [{ kind: 'note', rev: REV(1) }] },
    { blobs: [3] }, { blobs: Array(2001).fill('f') }, { moveId: 3 }, { generation: 1.5 },
  ].map(over => json({ moveId: 'm', generation: 2, items: [], blobs: [], after: null, ...over }))],
  ['a commit', () => commitMove(SERVER, COMMIT), [json({ generation: 2 }), json({ generation: '2', keyUpdatedAt: 'now' }), json(null), json({ generation: 2, keyUpdatedAt: 'a\nb' })]],
  ['an old key', () => getOldWrappedKey(SERVER), [{ blob: 1 }, { kdfVersion: '1' }, { kdfIterations: null }, { updatedAt: undefined }].map(over =>
    json({ blob: 'b', kdfVersion: 1, kdfIterations: 2, updatedAt: 'then', ...over }))],
  ['an old page', () => pullOldPage(SERVER, '4', []), [{ notes: null }, { versions: {} }, { savedSearches: undefined }, { deletions: 1 }, { nextCursor: 5 }, { hasMore: 1 }, { hasMore: true, nextCursor: '4' }].map(over =>
    json({ notes: [], versions: [], savedSearches: [], deletions: [], nextCursor: '4', hasMore: false, ...over }))],
  ['an old file', () => getOldBlob(SERVER, 'f'), [json({ id: 'f' }), json({ data: 3 }), json({ data: '%' })]],
])('takes nothing from %s that isn\'t as it has to be', async (_name, call, answers) => {
  for (const answer of answers) {
    script(answer);
    expect((await failure(call())).reason).toBe('unreadable_reply');
  }
});

describe('a refusal', () => {
  it('says which device moves the account, and since when nothing was heard of it', async () => {
    script(json({ code: 'move_in_progress', device: 'Phone', lastActivity: 'then' }, 409), json({ code: 'move_in_progress', device: null }, 409), json({ code: 'move_in_progress', device: 1, lastActivity: {} }, 409));
    expect(await failure(startMove(SERVER, false))).toMatchObject({ reason: 'move_in_progress', details: { device: 'Phone', lastActivity: 'then' }, message: 'Sealed sync failed: move_in_progress' });
    expect((await failure(startMove(SERVER, false))).details).toEqual({ device: null });
    expect((await failure(startMove(SERVER, false))).details).toEqual({});
  });

  it('says what the copy lacks, a thousand long names too', async () => {
    const items = Array.from({ length: 900 }, (_, n) => ({ kind: 'version', id: `${n}`.padEnd(200, '"') }));
    script(json({ code: 'copy_incomplete', absent: { items, blobs: ['', 'f'] } }, 409));
    expect(await failure(commitMove(SERVER, COMMIT))).toMatchObject({ reason: 'copy_incomplete', details: { absent: { items, blobs: ['', 'f'] } } });
    for (const absent of [undefined, null, { items: [] }, { items: [{ kind: 'note' }], blobs: [] }, { items: [], blobs: [1] }, { items: [], blobs: [] }]) {
      script(json({ code: 'copy_incomplete', absent }, 409));
      expect((await failure(commitMove(SERVER, COMMIT))).details).toEqual({});
    }
  });
});

describe('items', () => {
  const sizes = () => asked.map(({ body }) => (body as { items: unknown[] }).items.length);
  const has = (init: RequestInit, n: number) => new TextDecoder().decode(init.body as Uint8Array).includes(ID(n));

  it('go a thousand at a time', async () => {
    script(empty(204), empty(204));
    expect(await putMoveItems(SERVER, 'm', Array.from({ length: 1001 }, (_, n) => item(n)))).toEqual([]);
    expect(sizes()).toEqual([1000, 1]);
  });

  it.each([[413, 'too_large'], [400, 'bad_request']])('that are refused with %s are halved, down to the one that is to blame', async (status, reason) => {
    const answer = (init: RequestInit) => empty(has(init, 3) ? status : 204);
    script(...Array(9).fill(answer));
    const taken: SealedItem[] = [];
    expect(await putMoveItems(SERVER, 'm', [1, 2, 3, 4, 5].map(n => item(n)), items => taken.push(...items))).toEqual([{ item: item(3), reason }]);
    expect(taken.map(({ id }) => id).sort()).toEqual([1, 2, 4, 5].map(ID));
    expect(sizes()).toEqual([5, 3, 2, 1, 2]);
  });

  it('end at any other refusal', async () => {
    script(json({ code: 'move_lost' }, 409));
    expect((await failure(putMoveItems(SERVER, 'm', [item(1), item(2)]))).reason).toBe('move_lost');
    script(empty(200));
    expect((await failure(putMoveItems(SERVER, 'm', [item(1)]))).reason).toBe('unexpected');
  });
});

it.each(['.', '..', '', 'a\nb'])('asks for no file by an id that no address can hold: %j', async id => {
  script();
  for (const call of [() => getOldBlob(SERVER, id), () => putMoveBlob(SERVER, 'm', id, new Uint8Array(29))]) expect((await failure(call())).reason).toBe('cannot_ask');
  expect(asked).toEqual([]);
});

it('ends the request under way when the person stops it, and sends none after that', async () => {
  const person = new AbortController();
  const server = { ...SERVER, signal: person.signal };
  script(({ signal }) => new Promise((_, reject) => {
    signal!.addEventListener('abort', () => reject(new Error('cut')));
    person.abort();
  }));
  expect((await failure(startMove(server, false))).reason).toBe('cancelled');
  expect((await failure(startMove(server, false))).reason).toBe('cancelled');
  expect(asked).toHaveLength(1);
});
