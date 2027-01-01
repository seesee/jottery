/** When a sealed sync starts, what stops it, and which entry points come to it */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { LOCAL_KEY, OTHER_PASSWORD, PASSWORD } from '../../test/secrets';
import {
  closeVault, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, sealed, sealedDeletion, serverBody, synced, SYNC_KEY, token, type JoinedVault,
} from '../../test/sealedVault';
import { inboxItems, isLocked, isSyncing, notes, remoteNoteUpdate, settings } from '../stores/appStore';
import { registerPendingSave } from '../utils/pendingSave';
import { toast } from '../utils/toast.svelte';
import { getDB, STORES } from './db';
import { changePassword, ensureServerWrappedKey, tryMigrateToEnvelope, uploadWrappedKeyToServer } from './initService';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { syncSealed } from './sealedSync';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { serverMissingAttachments } from './vaultHealthService';
import { joinAtOnce } from '../../test/joinAtOnce';

vi.mock('svelte-i18n', async importOriginal => ({
  ...await importOriginal<typeof import('svelte-i18n')>(),
  _: { subscribe: (run: (translate: (key: string) => string) => void) => { run(key => key); return () => {}; } },
}));

let vault: JoinedVault;

beforeEach(async () => {
  vault = await joinedVault();
  settings.set({ ...get(settings), syncEnabled: true });
});
afterEach(async () => {
  syncService.cancelPendingBackgroundSync();
  syncService.disableAutoSync();
  (syncService as unknown as { retryNotBefore: number }).retryNotBefore = 0;
  await closeVault();
  vi.restoreAllMocks();
  inboxItems.set([]);
  notes.set([]);
});

const json = (value: unknown, status = 200, headers = {}) => new Response(JSON.stringify(value), { status, headers });
const paths = () => vault.server.requests.map(({ method, path }) => `${method} ${path}`);
const onV2 = (answer: () => Response) => async ({ path }: FakeRequest) => path.startsWith('/api/v2/') ? answer() : undefined;

describe('a sealed sync stops, with nothing pushed or pulled,', () => {
  const vaultOf = (over: object) => () => { Object.assign(vault.server.vaultOf(vault.account), over); };
  it.each<[string, () => void | Promise<void>, string]>([
    ['with an earlier copy of the server', async () => { await joinAtOnce(SYNC_KEY, 4, vault.account.keyId); }, 'lowerGeneration'],
    ['with an earlier copy that is empty', async () => { await joinAtOnce(SYNC_KEY, 4, vault.account.keyId); vaultOf({ state: 'empty' })(); }, 'lowerGeneration'],
    ['when the key was changed', vaultOf({ keyId: 'AAAAAAAAAAAAAAAAAAAAAA' }), 'needsKey'],
    ['when the account was moved', vaultOf({ generation: 2 }), 'needsKey'],
    ['with notes from before only', vaultOf({ state: 'legacy' }), 'needsUpgrade'],
    ['with an empty server', vaultOf({ state: 'empty' }), 'serverEmpty'],
    ['with a server from before', () => { vault.server.before = onV2(() => json({}, 404)); }, 'oldServer'],
    ['when the device was revoked', () => vault.server.revoke(vault.account), 'revoked'],
    ['when the account is disabled', () => { vault.server.before = async () => json({ error: 'x' }, 403); }, 'disabled'],
    ['when the server is busy', () => { vault.server.before = async () => json({ error: 'x' }, 503, { 'Retry-After': '9' }); }, 'busy'],
    ['when the server fails', () => { vault.server.before = async () => json({ error: 'x' }, 500); }, 'serverError'],
    ['without a connection', () => { vault.server.before = async () => { throw new TypeError('Failed to fetch'); }; }, 'offline'],
    ['with a reply that makes no sense', () => { vault.server.before = async () => json({ state: 'what' }); }, 'unreadableReply'],
    ['when the app is locked', () => keyManager.clearMasterKey(), 'locked'],
    ['when it has left the account', () => syncRepository.leave(), 'left'],
  ])('%s', async (_what, arrange, reason) => {
    await noteService.createNote('mine');
    await arrange();
    const outcome = await syncSealed(vault.account);
    expect(outcome.stopped).toBe(reason);
    expect(paths().filter(path => /sync\/(push|pull)|blobs/.test(path))).toEqual([]);
    expect(outcome).toMatchObject({ pushed: 0, pulled: 0 });
  });

  it('for a fault of the app itself, and tells of it', async () => {
    const fault = new Error('a fault');
    vi.spyOn(syncRepository, 'openDevice').mockRejectedValue(fault);
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'failed', error: fault });
  });
});

describe('an account that changes during a sync', () => {
  it.each<[string, object, string]>([
    ['is asked for again, and its new key is the reason', { generation: 5 }, 'needsKey'],
    ['that was put back to a copy from before stops as that', { generation: 3 }, 'lowerGeneration'],
    ['that only refused once is tried again later', {}, 'moving'],
  ])('%s', async (_what, over, reason) => {
    await joinAtOnce(SYNC_KEY, 4, vault.account.keyId);
    vault.server.vaultOf(vault.account).generation = 4;
    await noteService.createNote('mine');
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/sync/push') return undefined;
      Object.assign(vault.server.vaultOf(vault.account), over);
      return json({ error: 'x', code: 'vault_changed' }, 409);
    };
    expect((await syncSealed(vault.account)).stopped).toBe(reason);
    expect(paths()).not.toContain('POST /api/v2/sync/pull');
  });

  it('stores nothing of a page that came after leaving', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    vault.server.after = async ({ path }) => {
      if (path === '/api/v2/sync/pull') await syncRepository.leave();
      return undefined;
    };
    expect((await syncSealed(vault.account)).stopped).toBe('left');
    expect(await getDB().count(STORES.NOTES)).toBe(0);
    expect(await syncRepository.isJoined()).toBe(false);
  });

  it('stores nothing of a page that came after joining another', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    vault.server.after = async ({ path }) => {
      if (path === '/api/v2/sync/pull') await joinAtOnce(SYNC_KEY, 7, vault.account.keyId);
      return undefined;
    };
    expect((await syncSealed(vault.account)).stopped).toBe('left');
    expect(await getDB().count(STORES.NOTES)).toBe(0);
    expect(await syncRepository.getSealedDevice()).toEqual({ generation: 7, keyId: vault.account.keyId });
  });

  it('ends when the app is locked, and the next goes on', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    const key = keyManager.getMasterKey()!;
    vault.server.after = async ({ path }) => {
      if (path === '/api/v2/sync/pull') keyManager.clearMasterKey();
      return undefined;
    };
    expect((await syncSealed(vault.account)).stopped).toBe('locked');
    expect(await getDB().count(STORES.NOTES)).toBe(0);
    vault.server.after = undefined;
    keyManager.setMasterKey(key);
    await synced(vault);
    expect(await getDB().count(STORES.NOTES)).toBe(1);
  });
});

describe('two syncs at once', () => {
  it('are impossible in one tab, however long the first takes', async () => {
    const outcomes: unknown[] = [];
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/vault') return undefined;
      vi.setSystemTime(new Date(Date.parse(NOW) + 60 * 60 * 1000));
      outcomes.push((await syncSealed(vault.account)).stopped, await syncService.syncNow());
      expect(get(isSyncing)).toBe(true); // It isn't taken for one that got stuck
      return undefined;
    };
    settings.set({ ...get(settings), syncEnabled: true });
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(outcomes).toEqual(['alreadySyncing', { success: false, error: 'Sync already in progress' }]);
    expect(paths().filter(path => path === 'GET /api/v2/vault')).toHaveLength(1);
  });

  it('are impossible in two, by a lock that is held to the end', async () => {
    const held = new Set<string>();
    const request = vi.fn(async (name: string, options: { mode: string; ifAvailable: boolean }, run: (lock: object | null) => Promise<unknown>) => {
      expect(options).toEqual({ mode: 'exclusive', ifAvailable: true });
      if (held.has(name)) return run(null);
      held.add(name);
      try {
        return await run({ name });
      } finally {
        held.delete(name);
      }
    });
    vi.stubGlobal('navigator', { onLine: true, locks: { request } });
    vault.server.before = async () => { expect(held.size).toBe(1); return undefined; };
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    expect(held.size).toBe(0);

    held.add(request.mock.calls[0][0]); // Another tab has it
    vault.server.requests = [];
    expect((await syncSealed(vault.account)).stopped).toBe('alreadySyncing');
    expect(vault.server.requests).toEqual([]);
  });

  it('are possible again after one that failed', async () => {
    await expect(alone(async () => { throw new Error('x'); })).rejects.toThrow('x');
    await expect(alone(async () => 1)).resolves.toBe(1);
  });
});

describe('rounds', () => {
  it('end with the first if nothing is left to push', async () => {
    await noteService.createNote('mine');
    await synced(vault);
    expect(paths().filter(path => path === 'POST /api/v2/sync/pull')).toHaveLength(1);
  });

  it('go up to three, however often another device is quicker', async () => {
    const note = await noteService.createNote('mine');
    let turn = 0;
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/sync/push') return undefined;
      // Deleted again and again, on top of what is there, so that each push is refused
      const head = await serverBody<'note' | 'deletion'>(vault, 'note', note.id);
      vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token(`gone ${++turn}`), ...head?.hashChain ?? []]));
      return undefined;
    };
    const { error } = await syncSealed(vault.account);
    if (error) throw error;
    expect(paths().filter(path => path === 'POST /api/v2/sync/pull')).toHaveLength(3);
    vault.server.before = undefined;
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ type: 'note', content: 'mine' });
  });
});

describe('what another device sends while a sync runs', () => {
  let tell: () => void;
  const pulls = () => paths().filter(path => path.endsWith('/sync/pull')).length;
  /** Just after the sync has read what there is. The server tells of it once */
  const comesAfterThePull = (andThen = () => {}) => {
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      vault.server.after = undefined;
      vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
      tell();
      andThen();
      return undefined;
    };
  };

  beforeEach(async () => {
    vi.stubGlobal('EventSource', class {
      static OPEN = 1;
      readyState = 1;
      addEventListener(_name: string, listener: () => void) { tell = listener; }
      close() {}
    });
    vault.server.before = async ({ path }) => path === '/api/v1/sync/events/token' ? json({ token: 'token' }) : undefined;
    await syncService.connectToSyncEvents();
  });
  afterEach(() => syncService.disconnectFromSyncEvents());

  it('is fetched by the same call, and doesn\'t wait for whatever syncs next', async () => {
    comesAfterThePull();
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(get(notes).map(({ content }) => content)).toEqual(['theirs']);
    expect(pulls()).toBe(2);
    await syncService.syncNow();
    expect(pulls()).toBe(3);
  });

  it('is fetched at once while nothing runs, and doesn\'t wait for whatever syncs next', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    tell();
    await vi.waitFor(() => expect(get(notes).map(({ content }) => content)).toEqual(['theirs']));
    await vi.waitFor(() => expect(get(isSyncing)).toBe(false));
    expect(pulls()).toBe(1);
  });

  /** The first sync ends in one way, and the one that follows it in another */
  const ends = (...ways: boolean[]) => {
    vi.spyOn(syncService as unknown as { syncOnce: (full: boolean) => Promise<{ success: boolean; error?: string }> }, 'syncOnce')
      .mockImplementation(async () => {
        const isGood = ways.shift()!;
        if (ways.length > 0) (syncService as unknown as { hasNews: boolean }).hasNews = true;
        return isGood ? { success: true } : { success: false, error: 'no' };
      });
  };
  it.each([
    ['a full one that failed isn\'t called good for the ordinary one after it', true, [false, true], false],
    ['one that went well isn\'t called failed for the one after it', false, [true, false], true],
    ['nor is a full one', true, [true, false], true],
    ['an ordinary one that failed is made good by the one after it', false, [false, true], true],
    ['and isn\'t if that fails too', false, [false, false], false],
  ])('%s', async (_name, isFull, ways, success) => {
    ends(...ways);
    expect((await syncService.syncNow(isFull)).success).toBe(success);
  });

  it('isn\'t asked for any more by a device that has been locked or disconnected since', async () => {
    comesAfterThePull(() => syncService.disconnectFromSyncEvents());
    await syncService.syncNow();
    expect(pulls()).toBe(1);
  });
});

describe('syncNow', () => {
  it.each([false, true])('of a joined device syncs sealed, and nothing else (full: %s)', async full => {
    await noteService.createNote('mine');
    await synced(vault);
    vault.server.requests = [];
    expect(await syncService.syncNow(full)).toEqual({ success: true });
    expect(paths()).toEqual(['GET /api/v2/vault', 'POST /api/v2/sync/pull']);
    expect(await syncRepository.getMetadata()).toMatchObject({ lastSyncAt: NOW });
    expect(await syncRepository.getMetadata()).not.toHaveProperty('pullCursor');
  });

  it('of a device that hasn\'t joined asks nothing of version 2', async () => {
    await syncRepository.leave();
    await syncRepository.updateMetadata({ syncEnabled: true, syncEndpoint: vault.account.endpoint, apiKey: await encrypt(vault.account.apiKey), clientId: ID(901) });
    await noteService.createNote('mine');
    vault.server.before = async ({ path }) => path === '/api/v1/sync/pull'
      ? json({ notes: [], deletions: [], attachments: [], versions: [], serverTime: NOW, hasMore: false, totalCount: 0 })
      : path === '/api/v1/sync/push' ? json({ accepted: [], rejected: [], errors: [] }) : undefined;
    await syncService.syncNow();
    expect(paths().length).toBeGreaterThan(2);
    expect(paths().filter(path => path.includes('/v2/'))).toEqual([]);
  });

  it('saves what is being typed first', async () => {
    const note = await noteService.createNote('mine');
    const release = registerPendingSave(async () => { await noteService.updateNote(note.id, { content: 'typed' }); });
    isLocked.set(false);
    try {
      await syncService.syncNow();
    } finally {
      release();
    }
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'typed' });
  });

  it('shows what came, in the list and to the editor', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    await syncService.syncNow();
    expect(get(notes).map(({ content }) => content)).toEqual(['theirs']);
    expect(get(remoteNoteUpdate)).toEqual({ ids: [ID(1)] });
  });

  it('shows what had come before it was stopped', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    for (let n = 2; n < 103; n++) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(n) })));
    let pulls = 0;
    vault.server.before = async ({ path }) => path === '/api/v2/sync/pull' && ++pulls === 2 ? json({}, 500) : undefined;
    expect(await syncService.syncNow()).toEqual({ success: false, error: undefined });
    expect(get(notes)).toHaveLength(100);
    expect((await syncRepository.getMetadata())?.lastSyncAt).toBeUndefined();
  });

  it('shows all that came, and counts as a sync, though the push failed', async () => {
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    await noteService.createNote('mine');
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 500) : undefined;
    expect(await syncService.syncNow()).toEqual({ success: false, error: undefined });
    expect(get(notes)).toHaveLength(2);
    expect((await syncRepository.getMetadata())?.lastSyncAt).toBe(NOW);
  });

  it.each<[number, object, string | undefined]>([
    [401, {}, 'sync.deviceRevoked'], [403, {}, 'sync.accountDisabled'], [507, { code: 'storage_quota_exceeded' }, 'sync.storageQuotaExceeded'],
    [500, {}, undefined],
  ])('tells of an answer %s as today\'s sync does', async (status, body, message) => {
    const error = vi.spyOn(toast, 'error');
    await noteService.createNote('mine');
    vault.server.before = async ({ path }) => status !== 507 || path === '/api/v2/sync/push' ? json(body, status) : undefined;
    expect((await syncService.syncNow()).success).toBe(false);
    expect(error.mock.calls.map(([text]) => text)).toEqual(message ? [message] : []);
    expect(paths().includes('POST /api/v2/sync/pull')).toBe(status === 507);
  });

  it('tells how many notes it put in the bin instead of deleting them', async () => {
    const error = vi.spyOn(toast, 'error');
    const made = [];
    for (let n = 0; n < 11; n++) made.push(await noteService.createNote(`note ${n}`));
    await synced(vault);
    for (const { id, contentHash } of made) vault.server.plant(vault.account, await sealedDeletion(vault.keys, id, [token('gone'), contentHash!]));
    await syncService.syncNow();
    expect(error.mock.calls.map(([text]) => text)).toEqual(['sync.massDeletionHeld']);
  });

  it('lists the files that nobody has, until somebody has', async () => {
    const attachment = { id: ID(60), filename: 'a.txt', mimeType: 'text/plain', size: 5, createdAt: EARLIER, extra: {} };
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: [attachment] })));
    await syncService.syncNow();
    expect(get(serverMissingAttachments)).toEqual([{ noteId: ID(1), attachmentIds: [ID(60)] }]);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ hashChain: [token('without'), token('theirs')] })));
    await syncService.syncNow();
    expect(get(serverMissingAttachments)).toEqual([]);
  });

  it('waits as long as a busy server asks', async () => {
    vault.server.before = async () => json({}, 503, { 'Retry-After': '30' });
    await syncService.syncNow();
    const { length } = vault.server.requests;
    expect(await syncService.syncNow()).toMatchObject({ error: 'Rate limited' });
    expect(vault.server.requests).toHaveLength(length);
  });

  it('is no longer under way once it has ended', async () => {
    vault.server.before = async () => { expect(get(isSyncing)).toBe(true); return undefined; };
    await syncService.syncNow();
    expect(get(isSyncing)).toBe(false);
  });

  it('fetches the inbox if something waits in it, and leaves out what was accepted here', async () => {
    const item = (n: number) => ({ id: ID(n), content: `item ${n}`, tags: [], createdAt: EARLIER, sizeBytes: 6 });
    vault.server.vaultOf(vault.account).inbox = [item(70), item(71), { id: 'no uuid' }];
    await syncRepository.addAcceptedInboxId(ID(71));
    vault.server.before = async ({ method }) => method === 'DELETE' ? json({}, 500) : undefined;
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(get(inboxItems).map(({ id }) => id)).toEqual([ID(70)]);
    expect(paths()).toContain(`DELETE /api/v1/inbox/${ID(71)}`); // Tried again, as it wasn't told yet

    vault.server.vaultOf(vault.account).inbox = [];
    vault.server.requests = [];
    await syncService.syncNow();
    expect(get(inboxItems)).toEqual([]);
    expect(paths()).not.toContain('GET /api/v1/inbox');
  });

  it('keeps the inbox as it was if it can\'t be fetched', async () => {
    vault.server.vaultOf(vault.account).inbox = [{}];
    inboxItems.set([{ id: ID(70) } as never]);
    vault.server.before = async ({ path }) => path === '/api/v1/inbox' ? json({}, 500) : undefined;
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(get(inboxItems)).toHaveLength(1);
  });
});

describe('the wrapped key of version 1', () => {
  it('is neither read nor written for a joined device', async () => {
    await ensureServerWrappedKey(PASSWORD);
    await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
    await expect(uploadWrappedKeyToServer(PASSWORD)).rejects.toThrow();
    expect(vault.server.requests).toEqual([]);
    expect(await getDB().getAll(STORES.ENCRYPTION)).toMatchObject([{ envelopeVersion: 1 }]);
  });

  it('of version 1 stays as it is when the password changes', async () => {
    await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(vault.server.requests.map(({ path }) => path)).toEqual(['/api/v2/vault/key']); // see sealedVault.test.ts
    expect(pushes(vault)).toEqual([]);
  });
});
