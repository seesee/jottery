/**
 * Everything that a device which hasn't joined a sealed account asks of its server, one by one,
 * and what it stores of that account. It has to stay as it was before sealed sync: servers and
 * other devices of every version go by it. This file passes on 52a8cb7a too, from before the
 * first code for joining.
 */
import { get } from 'svelte/store';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { cleanupTestDB } from '../../test/db-utils';
import { OTHER_PASSWORD, PASSWORD, SERVER } from '../../test/secrets';
import { notes, settings } from '../stores/appStore';
import { attachmentService } from './attachmentService';
import { authService } from './authService';
import { cryptoService } from './crypto';
import { closeDB, getDB, initDB, STORES } from './db';
import { changePassword, initialize, lock, unlock, uploadWrappedKeyToServer } from './initService';
import { keyManager, requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';

const NOW = '2026-12-01T10:00:00.000Z';
const USER = 'a0000000-0000-4000-8000-000000000900';
const CLIENT = 'a0000000-0000-4000-8000-000000000901';
const DEVICE_KEY = 'made-up-key-of-a-device';

interface Asked { method: string; path: string; key: string | null; body: unknown }
let asked: Asked[];
let isOffline: boolean;
/** The server's wrapped key, as it was sent */
let held: object | undefined;

const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } });

async function serve(input: RequestInfo | URL, init: RequestInit = {}): Promise<Response> {
  const url = new URL(String(input));
  const method = init.method ?? 'GET';
  const headers = new Headers(init.headers);
  const body = typeof init.body === 'string' ? JSON.parse(init.body) : init.body ? 'bytes' : undefined;
  asked.push({ method, path: url.pathname + url.search, key: headers.get('X-API-Key') ?? headers.get('Authorization'), body });
  if (isOffline) throw new TypeError('offline');
  switch (`${method} ${url.pathname}`) {
    case 'POST /api/v1/auth/register-device': return json({ apiKey: DEVICE_KEY, clientId: CLIENT, userId: USER, createdAt: NOW });
    case 'GET /api/v1/auth/wrapped-key': return held ? json(held) : json({ error: 'none' }, 404);
    case 'PUT /api/v1/auth/wrapped-key':
      held = { ...body as object, updatedAt: NOW };
      return json({ updatedAt: NOW });
    case 'POST /api/v1/sync/push': {
      const { notes: sent } = body as { notes: { id: string }[] };
      return json({ accepted: sent.map(({ id }) => ({ id, syncedAt: NOW, serverVersion: 1 })), rejected: [] });
    }
    case 'POST /api/v1/sync/pull': return json({ notes: [], attachments: [], versions: [], syncedAt: NOW, nextCursor: 'c1' });
    default: return url.pathname.startsWith('/api/v2/') ? json({ error: 'unknown' }, 401) : json({});
  }
}

/** Ciphertext, random ids and times differ in every run, so only that they are there is compared */
function masked(value: unknown, names: Map<string, string>): unknown {
  // The notes of a request are in the order of their random ids
  if (Array.isArray(value)) return value.map(each => masked(each, names)).sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([name, each]) => [name, masked(each, names)]));
  if (typeof value !== 'string') return value;
  if (/^\{"ciphertext/.test(value)) return '(encrypted)';
  if (/^eyJjaXBoZXJ0ZXh0/.test(value)) return '(encrypted, in base64)';
  if (/^\d{4}-\d\d-\d\dT[\d:.]+Z$/.test(value)) return '(time)';
  if (/^[A-Za-z0-9+/]{43}=$/.test(value)) return '(hash)';
  return [...names].reduce((text, [id, name]) => text.replaceAll(id, name), value).replace(/[0-9a-f]{8}-[0-9a-f-]{27}/g, '(id)');
}

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['Date'], now: new Date(NOW) });
  asked = [];
  isOffline = false;
  held = undefined;
  vi.stubGlobal('fetch', serve);
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  await initDB();
  await initialize(PASSWORD);
});

afterEach(async () => {
  syncService.cancelPendingBackgroundSync();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  keyManager.clearMasterKey();
  notes.set([]);
  closeDB();
  await cleanupTestDB();
});

it('a device that hasn\'t joined asks what it always has, from connecting to leaving', async () => {
  const names = new Map([[CLIENT, 'client'], [USER, 'user']]);
  const told: [step: string, requests: string[]][] = [];
  /** What a step asks for. What follows in the background is part of it */
  const step = async (name: string, act: () => Promise<unknown>) => {
    asked = [];
    await act();
    syncService.cancelPendingBackgroundSync();
    await vi.waitFor(async () => expect((await syncService.getSyncStatus()).isSyncing).toBe(false));
    told.push([name, asked.map(({ method, path, key, body }) =>
      `${method} ${masked(path, names)}${key?.includes(DEVICE_KEY) ? '' : ' (no key)'}${body === undefined ? '' : ` ${JSON.stringify(masked(body, names))}`}`)]);
  };

  await step('connect', async () => {
    const { apiKey, clientId, userId } = await authService.registerDevice(SERVER, 'person@example.org', 'the password of the account', 'device');
    await syncRepository.updateMetadata({
      syncEnabled: true, syncEndpoint: SERVER, clientId, userId, apiKey: JSON.stringify(await cryptoService.encryptText(apiKey, requireMasterKey())),
    });
    settings.set({ ...get(settings), syncEnabled: true, syncEndpoint: SERVER });
    await uploadWrappedKeyToServer(PASSWORD);
  });
  const note = await noteService.createNote('a note', ['tag']);
  names.set(note.id, 'note');
  const file = await attachmentService.addAttachment(new File(['a file'], 'file.txt', { type: 'text/plain' }));
  await noteService.updateNote(note.id, { attachments: [file] });
  const gone = await noteService.createNote('another');
  names.set(gone.id, 'gone');
  await step('sync', () => syncService.syncNow());
  await noteService.updateNote(note.id, { content: 'a note, changed' });
  await noteService.permanentlyDeleteNote(gone.id);
  await savedSearches.create('search', '#tag');
  await step('sync again', () => syncService.syncNow());
  await step('sync without changes', () => syncService.syncNow());
  await step('change the password', () => changePassword(PASSWORD, OTHER_PASSWORD));
  await step('change it back, offline', async () => {
    isOffline = true;
    await changePassword(OTHER_PASSWORD, PASSWORD);
    isOffline = false;
  });
  await step('lock and unlock', async () => {
    lock();
    await unlock(PASSWORD);
    await vi.waitFor(() => expect(asked).toHaveLength(2), { timeout: 20_000 }); // it doesn't wait for the server
  });
  await step('leave', () => syncRepository.clearAll());

  expect(told).toMatchSnapshot();
  expect(told.flatMap(([, requests]) => requests).filter(request => request.includes('/api/v2/'))).toEqual([]);
  // Nothing of sealed sync is stored for it either
  expect(await getDB().count(STORES.SEALED_SYNC)).toBe(0);
  for (const store of ['seen_accounts', 'sealed_move'] as const) {
    if (getDB().objectStoreNames.contains(store)) expect(await getDB().count(store)).toBe(0);
  }
}, 30_000);
