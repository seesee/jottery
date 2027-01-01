// @vitest-environment node
/**
 * Version 2 of the sync protocol, as docs/sync-protocol.md has it, against a server that is
 * scripted here: every byte sent, and everything a server can answer, true or not.
 */
import fs from 'node:fs';
import path from 'node:path';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Note, SealedItem } from '../types';
import { base64ToUint8Array } from '../utils/base64';
import { cryptoService } from './crypto';
import { keyManager } from './keyManager';
import {
  countedSize, getBlob, getItem, getVault, MAX_FILE_BYTES, MAX_ITEMS_REPLY_BYTES, pullItems, pushItems, putBlob, putVaultKey, SealedSyncError,
  type KeyCondition, type PushOutcome,
} from './sealedClient';
import { deriveSyncKeys, type SyncKeys } from './sealedFormat';
import { bodyOfNote, fileFrom, noteFrom, openSealed, sealBody, sealFile } from './sealedItems';

const fixture = JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../../docs/sealed-item-fixture.json'), 'utf8')) as {
  syncKey: string;
  keyId: string;
  items: Array<{ kind: 'note' | 'version' | 'search'; id: string; rev: string; sealed: string; body: string }>;
};

const API_KEY = 'secret-api-key';
const SERVER = { endpoint: 'https://sync.example.com', apiKey: API_KEY };
const VAULT = { generation: 3, keyId: fixture.keyId };
const AT = `generation=3&keyId=${fixture.keyId}`;
const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const REV = (n: number) => String(n).padStart(22, '0');
const DATA = base64ToUint8Array(fixture.items[0].sealed);
const MB = 1024 * 1024;

interface Received { method: string; url: string; headers: Headers; bytes: Uint8Array }
type Answer = Response | ((request: Received) => Response | Promise<Response>);

const network = setupServer();
let received: Received[];
let status: Answer;

/** Answer each request to version 2 in turn. More than there are answers for is a failure */
function script(...answers: Answer[]) {
  const left = [...answers];
  network.use(http.all('*', async ({ request }) => {
    const seen = {
      method: request.method, url: request.url, headers: request.headers, bytes: new Uint8Array(await request.arrayBuffer()),
    };
    received.push(seen);
    const answer = request.url.endsWith('/api/v1/sync/status') ? status : left.shift();
    if (!answer) throw new Error(`not expected: ${request.method} ${request.url}`);
    return typeof answer === 'function' ? answer(seen) : answer;
  }));
}

/** Answer every push by a rule */
const always = (answer: (request: Received) => Response) => network.use(http.all('*', async ({ request }) => {
  const seen = { method: request.method, url: request.url, headers: request.headers, bytes: new Uint8Array(await request.arrayBuffer()) };
  received.push(seen);
  return answer(seen);
}));

const json = (value: unknown, init?: ResponseInit) => HttpResponse.json(value as object, init);
const refusal = (statusCode: number, code?: string, headers?: Record<string, string>) =>
  json({ error: 'secret message', ...(code && { code }) }, { status: statusCode, headers });

beforeAll(() => network.listen({ onUnhandledFrame: 'error' }));
afterAll(() => network.close());
beforeEach(async () => {
  received = [];
  status = json({ clientId: 'device', deviceName: 'Web', serverLastModified: '', noteCount: 1 });
  const key = await crypto.subtle.importKey('raw', new Uint8Array(32).fill(7), 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32).fill(7), derivedAt: 1 });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  network.resetHandlers();
  keyManager.clearMasterKey();
});

async function failure(promise: Promise<unknown>): Promise<SealedSyncError> {
  const error = await promise.then(() => { throw new Error('did not fail'); }, (reason: unknown) => reason);
  expect(error).toBeInstanceOf(SealedSyncError);
  return error as SealedSyncError;
}

async function all(outcomes: AsyncIterable<PushOutcome>): Promise<PushOutcome[]> {
  const seen: PushOutcome[] = [];
  for await (const outcome of outcomes) seen.push(outcome);
  return seen;
}

const item = (n: number, over: Partial<SealedItem> = {}): SealedItem => ({
  kind: 'note', id: ID(n), noteId: null, rev: REV(n), ancestors: [], blobs: [], gone: false, data: DATA, ...over,
});
const version = (n: number, note: number, over: Partial<SealedItem> = {}) => item(n, { kind: 'version', noteId: ID(note), ...over });
const onWire = ({ data, ...rest }: SealedItem) => ({ ...rest, data: Buffer.from(data).toString('base64') });
const named = ({ kind, id }: { kind: string; id: string }) => ({ kind, id });

const sentItems = ({ bytes }: Received): Array<{ kind: string; id: string; rev: string }> => JSON.parse(new TextDecoder().decode(bytes)).items;
/** A server that takes everything */
const takes = (request: Received) => json({
  accepted: sentItems(request).map(({ kind, id, rev }) => ({ kind, id, rev })), rejected: [], skipped: [], missingBlobs: [],
});
const pushed = () => received.map(request => sentItems(request).map(({ id }) => Number(id.slice(-12))));

const readyVault = {
  state: 'ready', generation: 3, keyId: fixture.keyId, wrappedKey: 'secret wrapped key', keyUpdatedAt: '2026-12-30T10:00:00.123456+00:00', move: null, sealedSync: true,
};
const page = (items: unknown[], over: object = {}) => ({ items, nextCursor: 'v2.3.9', hasMore: false, remaining: 0, inboxCount: 0, ...over });

/** One call of each kind, for what they all have in common */
const CALLS: Array<[string, () => Promise<unknown>]> = [
  ['getVault', () => getVault(SERVER)],
  ['pushItems', () => all(pushItems(SERVER, VAULT, [item(1)]))],
  ['pullItems', () => pullItems(SERVER, VAULT, '')],
  ['getItem', () => getItem(SERVER, VAULT, 'note', ID(1))],
  ['putBlob', () => putBlob(SERVER, VAULT, ID(1), DATA)],
  ['getBlob', () => getBlob(SERVER, VAULT, ID(1))],
  ['putVaultKey', () => putVaultKey(SERVER, { ...VAULT, wrappedKey: 'secret wrapped key' }, { replace: true })],
];

describe('what is sent', () => {
  const text = ({ bytes }: Received) => new TextDecoder().decode(bytes);

  it('asks for the vault', async () => {
    script(json(readyVault));
    await getVault({ ...SERVER, endpoint: 'https://sync.example.com/' });
    expect(received).toMatchObject([{ method: 'GET', url: 'https://sync.example.com/api/v2/vault', bytes: new Uint8Array() }]);
    expect(received[0].headers.get('authorization')).toBe(`Bearer ${API_KEY}`);
  });

  it('keeps to an address with a path', async () => {
    script(json(readyVault));
    await getVault({ ...SERVER, endpoint: 'https://example.com/notes/' });
    expect(received[0].url).toBe('https://example.com/notes/api/v2/vault');
  });

  it('pushes items, byte for byte', async () => {
    script(takes);
    await all(pushItems(SERVER, VAULT, [
      item(1, { ancestors: [REV(7), REV(8)], blobs: [ID(9)], data: new Uint8Array([2, 251, 255, ...new Uint8Array(26)]) }),
    ]));

    expect(received).toMatchObject([{ method: 'POST', url: 'https://sync.example.com/api/v2/sync/push' }]);
    expect(received[0].headers.get('content-type')).toBe('application/json');
    expect(received[0].headers.get('authorization')).toBe(`Bearer ${API_KEY}`);
    expect(text(received[0])).toBe(
      `{"generation":3,"keyId":"${fixture.keyId}","items":[{"kind":"note","id":"${ID(1)}","noteId":null,"rev":"${REV(1)}",`
      + `"ancestors":["${REV(7)}","${REV(8)}"],"blobs":["${ID(9)}"],"gone":false,"data":"Avv/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}`
    );
  });

  it('pulls a page from a cursor', async () => {
    script(json(page([])), json(page([])));
    await pullItems(SERVER, VAULT, '');
    await pullItems(SERVER, VAULT, 'v2.3."9"', 500);

    expect(received.map(({ method, url }) => `${method} ${url}`)).toEqual(Array(2).fill('POST https://sync.example.com/api/v2/sync/pull'));
    expect(received[0].headers.get('content-type')).toBe('application/json');
    expect(received.map(text)).toEqual([
      `{"generation":3,"keyId":"${fixture.keyId}","cursor":"","limit":100}`,
      `{"generation":3,"keyId":"${fixture.keyId}","cursor":"v2.3.\\"9\\"","limit":500}`,
    ]);
  });

  it.each([
    [`${ID(1)}:3`, 'a0000000-0000-4000-8000-000000000001%3A3'],
    ['a/b%2F?#&+ é', 'a%2Fb%252F%3F%23%26%2B%20%C3%A9'],
  ])('names an item and a file by an id like %s, escaped', async (id, escaped) => {
    script(json(onWire(version(1, 1, { id }))), new HttpResponse(DATA), new HttpResponse(null, { status: 201 }));
    await getItem(SERVER, VAULT, 'version', id);
    await getBlob(SERVER, VAULT, id);
    await putBlob(SERVER, VAULT, id, DATA);

    expect(received.map(({ method, url }) => `${method} ${url}`)).toEqual([
      `GET https://sync.example.com/api/v2/items/version/${escaped}?${AT}`,
      `GET https://sync.example.com/api/v2/blobs/${escaped}?${AT}`,
      `PUT https://sync.example.com/api/v2/blobs/${escaped}?${AT}`,
    ]);
  });

  it.each(['.', '..', '', 'a\nb', 'a\ud83d', 'x'.repeat(201)])('asks for nothing by an id that no address can hold: %j', async id => {
    script();
    for (const call of [() => getItem(SERVER, VAULT, 'note', id), () => getBlob(SERVER, VAULT, id), () => putBlob(SERVER, VAULT, id, DATA)]) {
      expect((await failure(call())).reason).toBe('cannot_ask');
    }
    expect(received).toEqual([]);
  });

  it('sends a file as its bytes', async () => {
    script(new HttpResponse(null, { status: 201 }), new HttpResponse(null, { status: 200 }));
    const every = Uint8Array.from({ length: 256 }, (_, index) => index);

    expect(await putBlob(SERVER, VAULT, ID(1), every)).toBe('stored');
    expect(await putBlob(SERVER, VAULT, ID(1), every)).toBe('held');

    expect(received[0].headers.get('content-type')).toBe('application/octet-stream');
    expect(received[0].headers.get('authorization')).toBe(`Bearer ${API_KEY}`);
    expect(received[0].bytes).toEqual(every);
  });
});

describe('the vault', () => {
  it.each([
    readyVault,
    { ...readyVault, move: { device: null, startedAt: '2026-12-30T10:00:00Z', lastActivity: '2026-12-30T10:01:00Z', mine: false }, sealedSync: false },
    { state: 'legacy', generation: 0, keyId: null, wrappedKey: null, keyUpdatedAt: null, move: null, sealedSync: true },
    { state: 'empty', generation: 2 ** 53 - 1, keyId: null, wrappedKey: null, keyUpdatedAt: null, move: null, sealedSync: true },
  ])('is given as it is: $state, $generation', async vault => {
    script(json({ ...vault, later: 'field' }));
    expect(await getVault(SERVER)).toEqual(vault);
  });

  it.each<[string, unknown]>([
    ['not an object', [readyVault]],
    ['nothing', null],
    ['an unknown state', { ...readyVault, state: 'closed' }],
    ['no generation', { ...readyVault, generation: undefined }],
    ['a generation as text', { ...readyVault, generation: '3' }],
    ['half a generation', { ...readyVault, generation: 2.5 }],
    ['a generation below 0', { ...readyVault, generation: -1 }],
    ['a generation too large to hold', { ...readyVault, generation: 2 ** 53 }],
    ['ready at 0', { ...readyVault, generation: 0 }],
    ['no key id', { ...readyVault, keyId: null }],
    ['a key id that is none', { ...readyVault, keyId: 'secret' }],
    ['no wrapped key', { ...readyVault, wrappedKey: null }],
    ['a wrapped key that is no text', { ...readyVault, wrappedKey: {} }],
    ['a wrapped key that is too long', { ...readyVault, wrappedKey: 'é'.repeat(4097) }],
    ['no time of the key', { ...readyVault, keyUpdatedAt: null }],
    ['a time of the key that no header can hold', { ...readyVault, keyUpdatedAt: '2026 ☃' }],
    ['a time of the key that a header would change', { ...readyVault, keyUpdatedAt: '2026 ' }],
    ['a key though it is empty', { ...readyVault, state: 'empty' }],
    ['no word on a move', { ...readyVault, move: undefined }],
    ['a move that is text', { ...readyVault, move: 'secret' }],
    ['a move without its owner', { ...readyVault, move: { device: 'a', startedAt: 'a', lastActivity: 'b' } }],
    ['a device that is no name', { ...readyVault, move: { device: 1, startedAt: 'a', lastActivity: 'b', mine: true } }],
    ['no word on sealed sync', { ...readyVault, sealedSync: null }],
  ])('is not taken from a reply with %s', async (_name, vault) => {
    script(json(vault));
    expect((await failure(getVault(SERVER))).reason).toBe('unreadable_reply');
  });
});

describe('the wrapped key', () => {
  const KEY = { ...VAULT, wrappedKey: '{"v":2}' };
  const stored = { generation: 3, keyUpdatedAt: '2026-12-30T10:00:00.123456+00:00' };
  const body = `"generation":3,"keyId":"${fixture.keyId}","wrappedKey":"{\\"v\\":2}"`;

  it.each<[string, KeyCondition, string, string | null]>([
    ['the first', { replace: false }, `{${body},"replace":false}`, null],
    ['one in place of any', { replace: true }, `{${body},"replace":true}`, null],
    ['one in place of the one that was seen', { ifUpdatedAt: stored.keyUpdatedAt }, `{${body}}`, stored.keyUpdatedAt],
  ])('is sent as %s', async (_what, condition, text, header) => {
    script(json(stored));
    expect(await putVaultKey(SERVER, KEY, condition)).toEqual(stored);
    expect(received).toMatchObject([{ method: 'PUT', url: 'https://sync.example.com/api/v2/vault/key' }]);
    expect(received[0].headers.get('content-type')).toBe('application/json');
    expect(received[0].headers.get('authorization')).toBe(`Bearer ${API_KEY}`);
    expect(received[0].headers.get('if-match')).toBe(header);
    expect(new TextDecoder().decode(received[0].bytes)).toBe(text);
  });

  it('isn\'t sent with a time that no header can hold', async () => {
    script();
    expect((await failure(putVaultKey(SERVER, KEY, { ifUpdatedAt: 'a\nb' }))).reason).toBe('cannot_ask');
    expect(received).toEqual([]);
  });

  it.each([null, [], {}, { ...stored, generation: 4 }, { ...stored, generation: '3' }, { ...stored, keyUpdatedAt: null }, { ...stored, keyUpdatedAt: 'a\nb' }].map(reply => ({ reply })))(
    'may or may not be stored after the reply $reply', async ({ reply }) => {
      script(json(reply));
      expect((await failure(putVaultKey(SERVER, KEY, { replace: true }))).reason).toBe('unreadable_reply');
    });
});

describe('a refusal', () => {
  it.each<[number, string | undefined, string]>([
    [409, 'vault_changed', 'vault_changed'],
    [409, 'key_changed', 'key_changed'],
    [409, 'move_in_progress', 'move_in_progress'],
    [409, 'move_lost', 'move_lost'],
    [409, 'copy_changed', 'copy_changed'],
    [409, 'copy_incomplete', 'copy_incomplete'],
    [426, 'update_required', 'update_required'],
    [507, 'storage_quota_exceeded', 'storage_quota_exceeded'],
    [507, undefined, 'storage_quota_exceeded'],
    [403, 'sealed_sync_off', 'sealed_sync_off'],
    [403, 'account_inactive', 'disabled'],
    [403, undefined, 'disabled'],
    [429, 'rate_limited', 'busy'],
    [503, undefined, 'busy'],
    [408, undefined, 'timed_out'],
    [500, undefined, 'server_error'],
    [502, undefined, 'server_error'],
    [504, undefined, 'server_error'],
    [405, undefined, 'unexpected'],
    [409, 'a_later_code', 'unexpected'],
    [204, undefined, 'unexpected'],
  ])('%s with the code %s is told as %s, whatever was asked', async (statusCode, code, reason) => {
    for (const [name, call] of CALLS) {
      network.resetHandlers();
      script(statusCode === 204 ? new HttpResponse(null, { status: 204 }) : refusal(statusCode, code));
      expect((await failure(call())).reason, name).toBe(reason);
      expect(received, name).toHaveLength(1); // never again by itself
      received = [];
    }
  });

  it.each<[string | undefined, number | undefined]>([['17', 17], ['0', undefined], ['-3', undefined], ['soon', undefined], [undefined, undefined], ['99999999', 3600]])(
    'says how long to wait, if it was told so: %s', async (header, seconds) => {
      for (const code of [408, 503, 429]) {
        script(refusal(code, undefined, header === undefined ? {} : { 'Retry-After': header }));
        expect((await failure(getVault(SERVER))).retryAfterSeconds).toBe(seconds);
        network.resetHandlers();
      }
    });

  it.each([400, 413])('%s for anything but several items is told as it is', async statusCode => {
    for (const [name, call] of CALLS.filter(([called]) => called !== 'pushItems')) {
      network.resetHandlers();
      script(refusal(statusCode));
      expect((await failure(call())).reason, name).toBe(statusCode === 400 ? 'bad_request' : 'too_large');
    }
  });

  it.each<[string, Response]>([
    ['is no JSON', new HttpResponse('<html>secret message</html>', { status: 409 })],
    ['is empty', new HttpResponse(null, { status: 409 })],
    ['is a list', json(['vault_changed'], { status: 409 })],
    ['has a code that is no text', json({ code: { vault_changed: 1 } }, { status: 409 })],
    ['has a name every object has as its code', json({ code: 'constructor' }, { status: 409 })],
    ['is longer than any', json({ code: 'vault_changed', error: 'x'.repeat(MB) }, { status: 409 })],
  ])('goes by its status alone if its body %s', async (_name, answer) => {
    script(answer);
    expect(await failure(getVault(SERVER))).toMatchObject({ reason: 'unexpected', status: 409 });
  });

  describe('of the key', () => {
    it('by a server that still takes it elsewhere means that the server is older', async () => {
      for (const [name, call] of CALLS) {
        network.resetHandlers();
        received = [];
        script(refusal(401, 'session_expired'));
        expect((await failure(call())).reason, name).toBe('old_server');
        expect(received[1], name).toMatchObject({ method: 'GET', url: 'https://sync.example.com/api/v1/sync/status' });
        expect(received[1].headers.get('authorization')).toBe(`Bearer ${API_KEY}`);
        status = json({ clientId: 'device' });
      }
    });

    it.each<[string, () => Answer, string]>([
      ['that refuses it there too', () => refusal(401), 'revoked'],
      ['that has closed the account', () => refusal(403), 'disabled'],
      ['that is too busy to say', () => refusal(503, undefined, { 'Retry-After': '5' }), 'busy'],
      ['that has failed', () => refusal(500), 'server_error'],
      ['that has no such address', () => refusal(404), 'unexpected'],
      ['that finds that request a bad one', () => refusal(400), 'unexpected'],
      ['that finds that request too large', () => refusal(413), 'unexpected'],
      ['that isn\'t one of jottery', () => new HttpResponse('<html></html>'), 'unreadable_reply'],
      ['that is gone by then', () => HttpResponse.error(), 'offline'],
    ])('by one %s doesn\'t', async (_name, answer, reason) => {
      status = answer();
      script(refusal(401));
      expect((await failure(getVault(SERVER))).reason).toBe(reason);
    });

    it('is asked about too if the whole of version 2 is not found', async () => {
      for (const call of [() => getVault(SERVER), () => pullItems(SERVER, VAULT, ''), () => all(pushItems(SERVER, VAULT, [item(1)]))]) {
        network.resetHandlers();
        status = json({ clientId: 'device' });
        script(refusal(404));
        expect((await failure(call())).reason).toBe('old_server');
      }
    });
  });

  it('is not the same as no answer', async () => {
    for (const [name, call] of CALLS) {
      network.resetHandlers();
      script(HttpResponse.error());
      expect((await failure(call())).reason, name).toBe('offline');
    }
  });

  it('tells nothing that is secret, in an error or a log', async () => {
    const logs = (['log', 'info', 'debug', 'warn', 'error'] as const).map(level => vi.spyOn(console, level));
    const secrets = [API_KEY, 'secret', Buffer.from(DATA).toString('base64').slice(0, 20)];
    const answers = [
      () => refusal(409, 'vault_changed'), () => refusal(500), () => new HttpResponse('secret'), () => json({ ...readyVault, state: 'secret' }),
      () => json({ accepted: ['secret'] }), () => HttpResponse.error(),
    ];
    for (const answer of answers) {
      for (const [, call] of CALLS) {
        network.resetHandlers();
        script(answer);
        const error = await call().then(() => undefined, (reason: unknown) => reason);
        if (error === undefined) continue; // a file is whatever bytes come
        const told = error as SealedSyncError;
        expect(told.cause).toBeUndefined();
        for (const secret of secrets) expect(`${JSON.stringify({ ...told })} ${told.message} ${told.stack}`).not.toContain(secret);
      }
    }
    for (const log of logs) expect(log).not.toHaveBeenCalled();

    // A key that no header can hold is quoted by the browser's own error
    const error = await failure(getVault({ ...SERVER, apiKey: 'secret\nkey' }));
    expect(`${error.message} ${error.stack} ${JSON.stringify({ ...error })}`).not.toContain('secret');
  });
});

describe('a fault on this device', () => {
  it('is never told as what the server thinks of an item', async () => {
    script();
    const items = Array.from({ length: 5 }, (_, n) => item(n));
    const server = { ...SERVER, apiKey: 'secret\nkey' };
    const seen: PushOutcome[] = [];
    const error = await failure((async () => {
      for await (const outcome of pushItems(server, VAULT, items)) seen.push(outcome);
    })());
    expect(error).toMatchObject({ reason: 'cannot_ask', status: undefined });
    expect(seen).toEqual([]);
    expect(received).toEqual([]);
    for (const call of [() => getVault(server), () => pullItems(server, VAULT, ''), () => getItem(server, VAULT, 'Note', ID(1)), () => getItem(SERVER, VAULT, 'Note', ID(1))]) {
      expect((await failure(call())).reason).toBe('cannot_ask');
    }
  });

  it('is not told so either if only the question about the key was refused', async () => {
    for (const statusCode of [400, 413]) {
      network.resetHandlers();
      received = [];
      status = refusal(statusCode);
      script(refusal(404));
      expect((await failure(all(pushItems(SERVER, VAULT, [item(1), item(2)])))).reason).toBe('unexpected');
      expect(received).toHaveLength(2);
    }
  });
});

describe('a push', () => {
  const rejection = (n: number, over: object = {}) => ({ kind: 'note', id: ID(n), head: null, ancestor: null, ...over });
  const reply = (over: object) => ({ accepted: [], rejected: [], skipped: [], missingBlobs: [], ...over });

  it('of nothing asks nothing', async () => {
    script();
    expect(await all(pushItems(SERVER, VAULT, []))).toEqual([]);
  });

  it('says what became of each item', async () => {
    const items = [item(1), version(2, 1), item(3), version(4, 3), item(5, { kind: 'search', gone: true }), item(6)];
    const head = item(3, { rev: REV(30), ancestors: [REV(31)], blobs: [ID(40)] });
    const ancestor = version(8, 3, { rev: REV(31) });
    script(json(reply({
      // In an order of its own, and with a version that is held as something else
      accepted: [{ kind: 'search', id: ID(5), rev: REV(5) }, { kind: 'version', id: ID(2), rev: REV(99) }, { kind: 'note', id: ID(1), rev: REV(1), later: 1 }],
      rejected: [{ kind: 'note', id: ID(6) }, rejection(3, { head: onWire(head), ancestor: { ...onWire(ancestor), later: 1 } })],
      skipped: [{ kind: 'version', id: ID(4) }],
      missingBlobs: [ID(40), ID(41)],
      later: true,
    })));

    const [outcome, ...more] = await all(pushItems(SERVER, VAULT, items));

    expect(more).toEqual([]);
    expect(outcome).toEqual({
      accepted: [{ item: items[4], rev: REV(5) }, { item: items[1], rev: REV(99) }, { item: items[0], rev: REV(1) }],
      rejected: [{ item: items[5] }, { item: items[2], head, ancestor }],
      skipped: [items[3]],
      refused: [],
      missingBlobs: [ID(40), ID(41)],
    });
  });

  it.each<[string, object]>([
    ['is a list', []],
    ['has no accepted', { accepted: undefined }],
    ['has null for rejected', { rejected: null }],
    ['has no missing files', { missingBlobs: undefined }],
    ['has more missing files than there can be', { missingBlobs: Array.from({ length: 1001 }, (_, n) => ID(n)) }],
    ['has a missing file that is no id', { missingBlobs: ['a\nb'] }],
    ['leaves an item out', { accepted: [] }],
    ['has an item twice', { accepted: [{ kind: 'note', id: ID(1), rev: REV(1) }, { kind: 'note', id: ID(1), rev: REV(1) }] }],
    ['has an item in two lists', { rejected: [rejection(1)] }],
    ['has an item that wasn\'t sent', { accepted: [{ kind: 'note', id: ID(1), rev: REV(1) }, { kind: 'note', id: ID(9), rev: REV(1) }] }],
    ['has an item of another kind', { accepted: [{ kind: 'search', id: ID(1), rev: REV(1) }] }],
    ['has the id in other letters', { accepted: [{ kind: 'note', id: ID(1).toUpperCase(), rev: REV(1) }] }],
    ['has no rev', { accepted: [{ kind: 'note', id: ID(1) }] }],
    ['has a rev that is none', { accepted: [{ kind: 'note', id: ID(1), rev: 'secret' }] }],
    ['has another rev for a note', { accepted: [{ kind: 'note', id: ID(1), rev: REV(2) }] }],
    ['skips what is no version', { accepted: [], skipped: [{ kind: 'note', id: ID(1) }] }],
    ['has something else than an item', { accepted: [ID(1)] }],
  ])('believes no reply that %s', async (_name, change) => {
    const right = reply({ accepted: [{ kind: 'note', id: ID(1), rev: REV(1) }] });
    script(json(Array.isArray(change) ? change : { ...right, ...change }));
    expect((await failure(all(pushItems(SERVER, VAULT, [item(1)])))).reason).toBe('unreadable_reply');
  });

  it('believes no server that rejects a version, which none does', async () => {
    script(json(reply({ rejected: [{ kind: 'version', id: ID(2) }] })));
    expect((await failure(all(pushItems(SERVER, VAULT, [version(2, 1)])))).reason).toBe('unreadable_reply');
  });

  it.each<[string, unknown]>([
    ['can\'t be read', { ...onWire(item(1)), data: '####' }],
    ['is another item', onWire(item(2))],
    ['is of another kind', onWire(item(1, { kind: 'search' }))],
    ['is no item', 'secret'],
  ])('says so if a rejection\'s copy %s, which is not the same as having none', async (_name, head) => {
    script(json(reply({ accepted: [{ kind: 'note', id: ID(3), rev: REV(3) }], rejected: [rejection(1, { head, ancestor: onWire(version(8, 1)) })] })));
    const [outcome] = await all(pushItems(SERVER, VAULT, [item(1), item(3)]));
    expect(outcome.rejected).toEqual([{ item: item(1), isUnreadable: true }]);
    expect(outcome.accepted).toHaveLength(1);
  });

  it.each<[string, unknown]>([
    ['can\'t be read', { kind: 'version' }],
    ['is of another note', onWire(version(8, 2))],
    ['is no version', onWire(item(8, { noteId: ID(1) }))],
  ])('has no ancestor if that %s', async (_name, ancestor) => {
    script(json(reply({ rejected: [rejection(1, { head: onWire(item(1, { rev: REV(7) })), ancestor })] })));
    const [outcome] = await all(pushItems(SERVER, VAULT, [item(1)]));
    expect(outcome.rejected).toEqual([{ item: item(1), head: item(1, { rev: REV(7) }) }]);
  });

  describe('is cut', () => {
    it('by count, at 1,000', async () => {
      always(takes);
      const outcomes = await all(pushItems(SERVER, VAULT, Array.from({ length: 2001 }, (_, n) => item(n))));
      expect(pushed().map(ids => ids.length)).toEqual([1000, 1000, 1]);
      expect(outcomes.flatMap(({ accepted }) => accepted)).toHaveLength(2001);
    });

    it('by bytes, at 4 MiB as the server counts them', async () => {
      always(takes);
      const size = 1.5 * MB;
      const large = new Uint8Array(size);
      expect(countedSize(item(1, { data: large }))).toBe(size + 2);
      // The second pair is over by one byte
      await all(pushItems(SERVER, VAULT, [
        item(1, { data: large }), item(2, { data: new Uint8Array(2.5 * MB - 4) }),
        item(3, { data: large }), item(4, { data: new Uint8Array(2.5 * MB - 3) }),
        item(5, { data: new Uint8Array(5 * MB) }), item(6),
      ]));
      expect(pushed()).toEqual([[1, 2], [3], [4], [5], [6]]);
    });

    it('with a note and its versions in one request where they fit, the note first', async () => {
      always(takes);
      const half = new Uint8Array(1.9 * MB);
      await all(pushItems(SERVER, VAULT, [
        version(11, 1), item(1, { data: half }), item(2, { data: half }), version(21, 2, { data: half }), version(12, 1), version(91, 9), item(3),
      ]));
      expect(pushed()).toEqual([[1, 11, 12], [2, 21, 91, 3]]);
    });

    it('through a note\'s versions if they can\'t all go with it', async () => {
      always(takes);
      const data = new Uint8Array(1.5 * MB);
      await all(pushItems(SERVER, VAULT, [item(1, { data }), version(11, 1, { data }), version(12, 1, { data }), version(13, 1, { data }), item(2)]));
      expect(pushed()).toEqual([[1, 11], [12, 13, 2]]);
    });

    it('where an item is there twice, which one request can\'t hold', async () => {
      always(takes);
      await all(pushItems(SERVER, VAULT, [item(1), item(1, { rev: REV(2) }), item(1, { kind: 'search' })]));
      expect(pushed()).toEqual([[1], [1, 1]]);
    });

    it('by halves after a 413, for the rest too, down to one item', async () => {
      always(request => {
        const size = (sentItems(request) as unknown as Array<{ data: string }>)
          .reduce((sum, { data }) => sum + Buffer.from(data, 'base64').length, 0);
        return size > 1200 * 1024 ? refusal(413) : takes(request);
      });
      const items = [1, 2, 3, 4, 5, 6, 7, 8, 9].map(n => item(n, { data: new Uint8Array((n === 6 ? 1400 : 400) * 1024) }));

      const outcomes = await all(pushItems(SERVER, VAULT, items));

      expect(outcomes.flatMap(({ accepted }) => accepted.map(({ item: { id } }) => id))).toEqual([1, 2, 3, 4, 5, 7, 8, 9].map(ID));
      expect(outcomes.flatMap(({ refused }) => refused)).toEqual([{ item: items[5], reason: 'too_large' }]);
      // Later requests don't try 4 MiB again
      expect(pushed()).toEqual([[1, 2, 3, 4, 5, 6, 7], [1, 2, 3, 4], [1, 2], [3, 4], [5], [6], [7, 8], [9]]);
    });

    it('by halves after a 400, until the bad ones are found', async () => {
      const bad = new Set([ID(3), ID(12)]);
      always(request => sentItems(request).some(({ id }) => bad.has(id)) ? refusal(400) : takes(request));
      const items = Array.from({ length: 16 }, (_, n) => item(n));

      const outcomes = await all(pushItems(SERVER, VAULT, items));

      expect(outcomes.flatMap(({ refused }) => refused)).toEqual([
        { item: items[3], reason: 'bad_request' }, { item: items[12], reason: 'bad_request' },
      ]);
      expect(outcomes.flatMap(({ accepted }) => accepted)).toHaveLength(14);
      expect(received.length).toBeLessThanOrEqual(1 + 2 * 2 * 4);
    });

    it('and one item by itself is always tried, and refused with its reason', async () => {
      script(refusal(413), refusal(400));
      const [large, wrong] = [item(1, { data: new Uint8Array(6 * MB) }), item(2)];
      const outcomes = await all(pushItems(SERVER, VAULT, [large, wrong]));
      const nothing = { accepted: [], rejected: [], skipped: [], missingBlobs: [] };
      expect(outcomes).toEqual([
        { ...nothing, refused: [{ item: large, reason: 'too_large' }] }, { ...nothing, refused: [{ item: wrong, reason: 'bad_request' }] },
      ]);
    });
  });

  it('gives what was answered before it failed', async () => {
    script(takes, refusal(409, 'vault_changed'));
    const seen: PushOutcome[] = [];
    const error = await failure((async () => {
      for await (const outcome of pushItems(SERVER, VAULT, Array.from({ length: 1001 }, (_, n) => item(n)))) seen.push(outcome);
    })());
    expect(error.reason).toBe('vault_changed');
    expect(seen[0].accepted).toHaveLength(1000);
  });

  it('asks nothing more once nobody waits for it', async () => {
    script(takes);
    for await (const outcome of pushItems(SERVER, VAULT, Array.from({ length: 1001 }, (_, n) => item(n)))) {
      expect(outcome.accepted).toHaveLength(1000);
      break;
    }
    expect(received).toHaveLength(1);
  });

  it('counts an item as the server does', () => {
    // counted_size in server/src/db/items.rs: data, ancestors as JSON, and twice the names of each file it links
    expect(countedSize(item(1, { data: new Uint8Array(100) }))).toBe(102);
    expect(countedSize(item(1, { data: new Uint8Array(100), ancestors: [REV(1), REV(2)] }))).toBe(100 + JSON.stringify([REV(1), REV(2)]).length);
    expect(countedSize(item(1, { data: new Uint8Array(100), blobs: ['é', 'é', 'ab'] }))).toBe(102 + 2 * 2 * (36 + 4 + 36 + 2));
    expect(countedSize(item(1, { data: new Uint8Array(100), blobs: ['ab'], gone: true }))).toBe(102);
  });
});

describe('a page', () => {
  it('is given whole, with what a later version added left out', async () => {
    const items = [item(1), version(2, 1, { ancestors: [REV(3)], blobs: [ID(4)] }), item(5, { kind: 'drawing', id: 'any/id' }), item(6, { gone: true })];
    script(json(page(items.map(each => ({ ...onWire(each), later: 1 })), { hasMore: true, remaining: 7, inboxCount: 2 })));
    expect(await pullItems(SERVER, VAULT, '')).toEqual({ items, unreadable: [], nextCursor: 'v2.3.9', hasMore: true, remaining: 7, inboxCount: 2 });
  });

  it.each<[string, object, object]>([
    ['data that is no base64', { data: '####' }, {}],
    ['data with a line feed', { data: `${Buffer.from(DATA).toString('base64')}\n` }, {}],
    ['data with a line feed inside', { data: Buffer.from(DATA).toString('base64').replace(/^.{40}/, '$&\n') }, {}],
    ['data without its padding', { data: Buffer.from(DATA.slice(0, 40)).toString('base64').replace(/=+$/, '') }, {}],
    ['data with bits set where none can be', { data: `${'A'.repeat(38)}B=` }, {}],
    ['data for URLs', { data: `${'A'.repeat(38)}-_` }, {}],
    ['data too short to be sealed', { data: Buffer.from(new Uint8Array(28)).toString('base64') }, {}],
    ['no data', { data: undefined }, {}],
    ['data that is no text', { data: [1, 2] }, {}],
    ['no id', { id: undefined }, { id: undefined }],
    ['an id that is no text', { id: 5 }, { id: undefined }],
    ['an empty id', { id: '' }, { id: undefined }],
    ['an id with a line feed', { id: 'a\nb' }, { id: undefined }],
    ['an id with a control character of eight bits', { id: 'a\u0085b' }, { id: undefined }],
    ['an id over 200 bytes', { id: 'é'.repeat(101) }, { id: undefined }],
    ['an id of 20 MB', { id: 'a'.repeat(20 * MB) }, { id: undefined }],
    ['a kind in capitals', { kind: 'Note' }, { kind: undefined }],
    ['a kind that is too long', { kind: 'a'.repeat(21) }, { kind: undefined }],
    ['no rev', { rev: null }, { rev: undefined }],
    ['a rev that is too long', { rev: REV(1) + '0' }, { rev: undefined }],
    ['ancestors that are no list', { ancestors: REV(1) }, {}],
    ['an ancestor that is no rev', { ancestors: ['x'] }, {}],
    ['no word on being gone', { gone: undefined }, {}],
    ['files that are no ids', { blobs: [null] }, {}],
    ['a noteId that is no id', { noteId: 5 }, {}],
    ['no noteId', { noteId: undefined }, {}],
    ['no noteId though it is a version', { kind: 'version', noteId: null }, { kind: 'version' }],
    ['a version that is gone', { kind: 'version', noteId: ID(1), gone: true }, { kind: 'version', noteId: ID(1) }],
  ])('names an item with %s, and has the rest', async (_name, change, known) => {
    script(json(page([{ ...onWire(item(1)), ...change }, onWire(item(2))])));
    const { items, unreadable } = await pullItems(SERVER, VAULT, '');
    expect(items).toEqual([item(2)]);
    expect(unreadable).toEqual([{ kind: 'note', id: ID(1), rev: REV(1), ...known }]);
  });

  it('has something else than an item without a name', async () => {
    script(json(page([null, 'secret', [], onWire(item(2))])));
    expect(await pullItems(SERVER, VAULT, '')).toMatchObject({ items: [{ id: ID(2) }], unreadable: [{}, {}, {}] });
  });

  it.each<[string, unknown]>([
    ['is no object', 'secret'],
    ['has no items', { ...page([]), items: undefined }],
    ['has more items than were asked for', page([onWire(item(1)), onWire(item(2)), onWire(item(3))])],
    ['has no cursor', page([], { nextCursor: undefined })],
    ['has an empty cursor', page([], { nextCursor: '' })],
    ['has a cursor that is no text', page([], { nextCursor: 9 })],
    ['has a cursor that is too long', page([], { nextCursor: 'x'.repeat(1025) })],
    ['has a cursor of 20 MB', page([], { nextCursor: 'x'.repeat(20 * MB) })],
    ['doesn\'t say whether there is more', page([], { hasMore: 'no' })],
    ['doesn\'t say how much is left', page([], { remaining: null })],
    ['has more left than there can be', page([], { remaining: 10_000_001 })],
    ['has less than none left', page([], { remaining: -1 })],
    ['doesn\'t say what is in the inbox', page([], { inboxCount: '1' })],
    // It would be asked for without end
    ['has more behind it but nothing in it', page([], { hasMore: true })],
    ['has more behind it but doesn\'t move', page([onWire(item(1))], { hasMore: true, nextCursor: 'here' })],
  ])('is not taken if it %s', async (_name, answer) => {
    script(json(answer));
    expect((await failure(pullItems(SERVER, VAULT, 'here', 2))).reason).toBe('unreadable_reply');
  });
});

describe('one item', () => {
  it('is given, or is not there', async () => {
    script(json(onWire(item(1))), refusal(404));
    expect(await getItem(SERVER, VAULT, 'note', ID(1))).toEqual(item(1));
    expect(await getItem(SERVER, VAULT, 'note', ID(1))).toBeNull();
    expect(received).toHaveLength(2); // a missing item is no older server
  });

  it.each<[string, unknown]>([
    ['another item', onWire(item(2))], ['an item of another kind', onWire(item(1, { kind: 'search' }))], ['a broken one', { id: ID(1) }], ['none', null],
  ])('is not taken if it is %s', async (_name, answer) => {
    script(json(answer));
    expect((await failure(getItem(SERVER, VAULT, 'note', ID(1)))).reason).toBe('unreadable_reply');
  });
});

describe('a reply', () => {
  /** One that says nothing of its length, and counts how much of it is read */
  function endless(chunk: Uint8Array, init?: ResponseInit) {
    const counter = { bytes: 0, isCancelled: false };
    const stream = new ReadableStream<Uint8Array>({
      pull(controller) { counter.bytes += chunk.length; controller.enqueue(chunk); },
      cancel() { counter.isCancelled = true; },
    }, { highWaterMark: 0 });
    vi.stubGlobal('fetch', async () => new Response(stream, init));
    return counter;
  }
  const spaces = new Uint8Array(4 * MB).fill(32);

  it.each<[string, () => Promise<unknown>, number]>([
    ['a vault', () => getVault(SERVER), 64 * 1024],
    ['a page', () => pullItems(SERVER, VAULT, ''), MAX_ITEMS_REPLY_BYTES],
    ['the answer to a push', () => all(pushItems(SERVER, VAULT, [item(1)])), MAX_ITEMS_REPLY_BYTES],
    ['an item', () => getItem(SERVER, VAULT, 'note', ID(1)), MAX_ITEMS_REPLY_BYTES],
    ['a file', () => getBlob(SERVER, VAULT, ID(1)), MAX_FILE_BYTES],
  ])('that never ends is read no further than it can be long: %s', async (_name, call, limit) => {
    const counter = endless(spaces);
    expect((await failure(call())).reason).toBe('reply_too_large');
    expect(counter.bytes).toBeGreaterThan(limit);
    expect(counter.bytes).toBeLessThanOrEqual(limit + 2 * spaces.length);
    expect(counter.isCancelled).toBe(true);
  });

  it('that refuses is read only for its code', async () => {
    const counter = endless(spaces, { status: 503, headers: { 'Retry-After': '9' } });
    expect(await failure(pullItems(SERVER, VAULT, ''))).toMatchObject({ reason: 'busy', retryAfterSeconds: 9 });
    expect(counter.bytes).toBeLessThanOrEqual(2 * spaces.length);
  });

  it('can be a page of 16 MiB and an item that is larger by itself', async () => {
    const data = new Uint8Array(11 * MB);
    script(json(page([onWire(item(1, { data })), onWire(item(2, { data: data.subarray(0, 5 * MB) }))])));
    const { items } = await pullItems(SERVER, VAULT, '');
    expect(items.map(each => each.data.length)).toEqual([11 * MB, 5 * MB]);
  });

  describe('that would take many times its size once it is read', () => {
    /** The longest part of the reply that was given to the parser. Node's fetch parses texts of its own when it opens connections */
    async function parsed(reply: string, ask: () => Promise<unknown>): Promise<{ longest: number; result: unknown }> {
      const parser = vi.spyOn(JSON, 'parse');
      const result = await ask().catch((error: SealedSyncError) => error.reason);
      const longest = Math.max(0, ...parser.mock.calls.filter(([text]) => reply.includes(text)).map(([text]) => text.length));
      parser.mockRestore();
      return { longest, result };
    }
    const answer = (text: string) => script(new HttpResponse(text));
    const bracket = (depth: number) => '['.repeat(depth) + ']'.repeat(depth);

    it.each<[string, string]>([
      ['of empty objects', `{"items":[${'{},'.repeat(2 * MB)}{}]}`],
      ['of numbers', `{"items":[${'0,'.repeat(2 * MB)}0]}`],
      ['of fields', `{${'"":0,'.repeat(MB)}"":0}`],
      ['of brackets', bracket(4 * MB)],
      ['of a few brackets', `{"items":${bracket(40)}}`],
      ['after a text with escapes', `{"a":"\\\\","b":"\\"","items":[${'{},'.repeat(2 * MB)}{}]}`],
      ['with a text that doesn\'t end after it', `[${'{},'.repeat(2 * MB)}"`],
    ])('is not read at all: %s', async (_name, text) => {
      for (const ask of [() => pullItems(SERVER, VAULT, ''), () => all(pushItems(SERVER, VAULT, [item(1)])), () => getItem(SERVER, VAULT, 'note', ID(1))]) {
        network.resetHandlers();
        answer(text);
        expect(await parsed(text, ask)).toEqual({ longest: 0, result: 'unreadable_reply' });
      }
    });

    it('is told by what is outside its texts', async () => {
      const later = `${'{[,'.repeat(MB)}\\"${'[{,'.repeat(MB)}\\`;
      script(json(page([onWire(item(1))], { later })));
      expect(await pullItems(SERVER, VAULT, '')).toMatchObject({ items: [{ id: ID(1) }] });
    });

    it('is not the fullest page that a server can send', async () => {
      // 16 MiB counted, at 25 bytes for each ancestor: 14 items with as many as one may have, and one with the rest
      const most = 47_662;
      const items = Array.from({ length: 15 }, (_, n) => item(n, { ancestors: Array<string>(n < 14 ? most : 3000).fill(REV(n)) }));
      expect(items.reduce((sum, each) => sum + countedSize(each), 0)).toBeGreaterThan(16 * MB - 60 * 1024);
      script(json(page(items.map(onWire))));
      expect((await pullItems(SERVER, VAULT, '')).items).toHaveLength(15);
    });

    it('is not a rejection with two copies that have as many ancestors and files as an item may', async () => {
      // Ids of three letters: 1 MiB of them is the most there can be, as there aren't enough shorter ones
      const letters = [...'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_!#$%&()*+./'];
      const blobs = letters.flatMap(a => letters.flatMap(b => letters.map(c => a + b + c))).slice(0, 349_525);
      const lists = { ancestors: Array<string>(47_662).fill(REV(5)), blobs };
      expect(blobs).toHaveLength(349_525);
      const rejected = [{ kind: 'note', id: ID(1), head: onWire(item(1, lists)), ancestor: onWire(version(2, 1, lists)) }];
      script(json({ accepted: [], rejected, skipped: [], missingBlobs: [] }));
      const [outcome] = await all(pushItems(SERVER, VAULT, [item(1)]));
      expect(outcome.rejected[0].ancestor?.blobs).toHaveLength(349_525);
    });
  });

  it('that isn\'t UTF-8 is not taken', async () => {
    script(new HttpResponse(new Uint8Array([0x7b, 0xff, 0x7d])));
    expect((await failure(getVault(SERVER))).reason).toBe('unreadable_reply');
  });
});

describe('a file', () => {
  let keys: SyncKeys;
  beforeEach(async () => { keys = await deriveSyncKeys(base64ToUint8Array(fixture.syncKey)); });

  it('is sealed, sent, fetched and opened', async () => {
    const key = keyManager.getMasterKey()!.key;
    const stored = new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(new Uint8Array([0, 255, 10]).buffer, key)));
    let held: Uint8Array | undefined;
    script(({ bytes }) => { held = bytes; return new HttpResponse(null, { status: 201 }); }, () => new HttpResponse(held!.slice()));

    await putBlob(SERVER, VAULT, ID(1), await sealFile(ID(1), stored.buffer as ArrayBuffer, keys));
    const fetched = await getBlob(SERVER, VAULT, ID(1));

    const again = JSON.parse(new TextDecoder().decode(await fileFrom(ID(1), fetched!, keys)));
    expect(new Uint8Array(await cryptoService.decryptBinary(again, key))).toEqual(new Uint8Array([0, 255, 10]));
  });

  it('that isn\'t there is not one that doesn\'t open', async () => {
    script(refusal(404), new HttpResponse(DATA), new HttpResponse(new Uint8Array(28)));
    expect(await getBlob(SERVER, VAULT, ID(1))).toBeNull();
    const wrong = await getBlob(SERVER, VAULT, ID(1));
    await expect(fileFrom(ID(1), wrong!, keys)).rejects.toMatchObject({ name: 'SealedDataError', reason: 'unreadable' });
    // Nothing that short can have been sealed
    expect((await failure(getBlob(SERVER, VAULT, ID(1)))).reason).toBe('unreadable_reply');
  });
});

describe('a request', () => {
  /** A network that answers when told to, and gives up as a browser does when the request is cancelled */
  function slowNetwork() {
    const state: { body?: ReadableStreamDefaultController<Uint8Array>; answer?: (init?: ResponseInit) => void; signal?: AbortSignal; asked: number } = { asked: 0 };
    vi.stubGlobal('fetch', (_url: string, { signal }: { signal: AbortSignal }) => new Promise<Response>((resolve, reject) => {
      state.asked++;
      state.signal = signal;
      state.answer = init => resolve(new Response(new ReadableStream<Uint8Array>({ start: controller => { state.body = controller; } }), init));
      signal.addEventListener('abort', () => {
        reject(signal.reason);
        try { state.body?.error(signal.reason); } catch { /* it had ended */ }
      });
    }));
    return state;
  }
  const settled = (promise: Promise<unknown>) => {
    const state = { isDone: false, reason: undefined as string | undefined };
    promise.then(() => { state.isDone = true; }, (error: SealedSyncError) => { state.isDone = true; state.reason = error.reason; });
    return state;
  };
  const MINUTE = 60_000;
  const wait = (ms: number) => vi.advanceTimersByTimeAsync(ms);
  beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }));

  it.each<[string, () => Promise<unknown>, number]>([
    ['the vault', () => getVault(SERVER), MINUTE / 2],
    ['a page', () => pullItems(SERVER, VAULT, ''), 2 * MINUTE],
    ['a file', () => getBlob(SERVER, VAULT, ID(1)), 2 * MINUTE],
    // As long as a line of 16 KiB a second takes to send it, besides
    ['a push of 3 MiB', () => all(pushItems(SERVER, VAULT, [item(1, { data: new Uint8Array(3 * MB) })])), 2 * MINUTE + 256_000],
    ['a file of 6 MiB', () => putBlob(SERVER, VAULT, ID(1), new Uint8Array(6 * MB)), 2 * MINUTE + 384_000],
    // The server gives up after 15 minutes, and says so
    ['a file of 60 MiB', () => putBlob(SERVER, VAULT, ID(1), new Uint8Array(60 * MB)), 16 * MINUTE],
  ])('without an answer ends in time: %s', async (_name, call, limit) => {
    const network = slowNetwork();
    const state = settled(call());
    await wait(limit - 1000);
    expect(state.isDone).toBe(false);
    await wait(2000);
    expect(state).toEqual({ isDone: true, reason: 'timed_out' });
    expect(network.signal?.aborted).toBe(true);
    expect(network.asked).toBe(1);
  });

  it('takes as long as a slow line needs, if something keeps coming', async () => {
    const network = slowNetwork();
    const text = new TextEncoder().encode(JSON.stringify(page([onWire(item(1))])));
    const state = settled(pullItems(SERVER, VAULT, ''));
    await wait(MINUTE);
    network.answer!();
    for (const byte of text.subarray(0, 40)) {
      await wait(0.9 * MINUTE);
      network.body!.enqueue(new Uint8Array([byte]));
    }
    await wait(0);
    network.body!.enqueue(text.slice(40));
    network.body!.close();
    await wait(0);
    expect(state).toEqual({ isDone: true, reason: undefined });
  });

  it('ends when nothing more comes', async () => {
    const network = slowNetwork();
    const state = settled(getBlob(SERVER, VAULT, ID(1)));
    network.answer!();
    await wait(0);
    network.body!.enqueue(DATA);
    await wait(MINUTE - 1000);
    expect(state.isDone).toBe(false);
    await wait(2000);
    expect(state).toEqual({ isDone: true, reason: 'timed_out' });
  });

  it('ends after an hour, however little keeps coming', async () => {
    const network = slowNetwork();
    const state = settled(getBlob(SERVER, VAULT, ID(1)));
    network.answer!();
    await wait(0);
    for (let minutes = 0; minutes < 61 && !state.isDone; minutes++) {
      network.body!.enqueue(new Uint8Array([0]));
      await wait(MINUTE - 1);
    }
    expect(state).toEqual({ isDone: true, reason: 'timed_out' });
  });

  it('ends when the connection breaks in the middle of an answer', async () => {
    const network = slowNetwork();
    const state = settled(pullItems(SERVER, VAULT, ''));
    network.answer!();
    await wait(0);
    network.body!.error(new TypeError('terminated'));
    await wait(0);
    expect(state).toEqual({ isDone: true, reason: 'offline' });
  });

  it.each(CALLS)('ends when the app is locked: %s', async (_name, call) => {
    for (const isAnswered of [false, true]) {
      keyManager.setMasterKey({ key: {} as CryptoKey, keyBytes: new Uint8Array(32), derivedAt: 1 });
      const network = slowNetwork();
      const state = settled(call());
      await wait(0);
      if (isAnswered) network.answer!();
      await wait(0);
      expect(state.isDone).toBe(false);

      keyManager.clearMasterKey();
      await wait(0);

      expect(state).toEqual({ isDone: true, reason: 'locked' });
      expect(network.signal?.aborted).toBe(true);
    }
  });

  it.each(CALLS)('isn\'t made while the app is locked: %s', async (_name, call) => {
    const network = slowNetwork();
    keyManager.clearMasterKey();
    expect((await failure(call())).reason).toBe('locked');
    expect(network.asked).toBe(0);
  });

  it('leaves no timer and no one waiting for the lock behind', async () => {
    const network = slowNetwork();
    const unsubscribed = vi.fn();
    vi.spyOn(keyManager, 'onLock').mockReturnValue(unsubscribed);
    for (const answer of [() => network.answer!({ status: 409 }), () => network.answer!()]) {
      const state = settled(getVault(SERVER));
      answer();
      await wait(0);
      network.body!.close();
      await wait(0);
      expect(state.isDone).toBe(true);
    }
    expect(unsubscribed).toHaveBeenCalledTimes(2);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe('what this client sends', () => {
  // The rules for an item in docs/sync-protocol.md, as server/src/api/v2/checks.rs has them
  const isAllowed = (sent: Record<string, unknown>) =>
    /^[a-z]{1,20}$/.test(sent.kind as string)
    && [sent.id, ...(sent.kind === 'version' ? [sent.noteId] : []), ...(sent.blobs as string[])].every(id => /^[^\p{Cc}]+$/u.test(id as string) && Buffer.byteLength(id as string) <= 200)
    && [sent.rev, ...(sent.ancestors as string[])].every(rev => /^[A-Za-z0-9_-]{22}$/.test(rev as string))
    && Buffer.from(sent.data as string, 'base64').toString('base64') === sent.data
    && Buffer.from(sent.data as string, 'base64').length >= 29;

  it('is allowed by the server, and opens as the fixtures say', async () => {
    const keys = await deriveSyncKeys(base64ToUint8Array(fixture.syncKey));
    const [given] = fixture.items;
    const opened = await openSealed({ ...item(1), ...given, data: base64ToUint8Array(given.sealed) }, keys);
    if (!opened.ok || opened.body.type !== 'note') throw new Error('did not open');
    // Taken from the fixture, stored here, and sent on
    const note: Note = await noteFrom(opened.body);
    always(takes);

    await all(pushItems(SERVER, VAULT, [await sealBody(await bodyOfNote(note, keys), keys)]));

    const [sent] = sentItems(received[0]) as unknown as Array<Record<string, unknown>>;
    expect(isAllowed(sent)).toBe(true);
    expect(named(sent as { kind: string; id: string })).toEqual({ kind: 'note', id: given.id });
    expect(sent.rev).toBe(given.rev);
    const again = await openSealed({ ...item(1), ...sent, data: base64ToUint8Array(sent.data as string) } as SealedItem & { kind: 'note' }, keys);
    expect(again).toEqual(opened);
  });
});
