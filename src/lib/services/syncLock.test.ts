/** Today's sync and an account that is joined meanwhile: neither runs in the middle of the other, in one tab or in two */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { closeVault, ID, joinedVault, NOW, SYNC_KEY, type JoinedVault } from '../../test/sealedVault';
import { OTHER_SERVER } from '../../test/secrets';
import { isSyncing, notes, settings, syncProgress } from '../stores/appStore';
import { arrayBufferToBase64 } from '../utils/base64';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { repairAttachment } from './vaultHealthService';
import { joinAtOnce } from '../../test/joinAtOnce';

let vault: JoinedVault;
let tabs: FakeLocks | undefined;

/** The Web Locks of a browser, as far as the app uses them: whoever can't have one at once goes without */
class FakeLocks {
  held: { name: string; mode: string }[] = [];
  /** Something that happens between the request and the lock */
  meanwhile?: () => Promise<unknown>;

  request = async (name: string, options: { mode?: string; ifAvailable?: boolean }, run: (lock: object | null) => Promise<unknown>) => {
    const { mode = 'exclusive', ifAvailable } = options;
    // One that waits for its turn would hold up all who come after it, today's syncs in other tabs too
    expect(ifAvailable).toBe(true);
    await this.meanwhile?.();
    if (this.held.some(each => each.name === name && (mode === 'exclusive' || each.mode === 'exclusive'))) return run(null);
    const lock = { name, mode };
    this.held.push(lock);
    try {
      return await run(lock);
    } finally {
      this.held = this.held.filter(each => each !== lock);
    }
  };
}

const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });
const join = () => joinAtOnce(SYNC_KEY, vault.account.generation, vault.account.keyId);
const paths = () => vault.server.requests.map(({ path }) => path);
const inProgress = { success: false, error: 'Sync already in progress' };

/** Version 1's server, which takes everything. `answer` can do something before an answer arrives, or give another */
function serveToday(answer: Partial<Record<'push' | 'pull' | 'file', () => Promise<object | void>>> = {}): void {
  vault.server.before = async ({ path, body }) => {
    if (path === '/api/v1/sync/push') {
      const sent = (body as { notes: { id: string }[] }).notes;
      return json(await answer.push?.() ?? { accepted: sent.map(({ id }) => ({ id, syncedAt: NOW, serverVersion: 1 })), rejected: [] });
    }
    if (path === '/api/v1/sync/pull') {
      return json({ notes: [], attachments: [], versions: [], syncedAt: NOW, nextCursor: 'c1', ...await answer.pull?.() });
    }
    if (path.startsWith('/api/v1/sync/attachments/')) return json(await answer.file?.() ?? {});
    return undefined;
  };
}

beforeEach(async () => {
  vault = await joinedVault();
  await syncRepository.leave();
  settings.set({ ...get(settings), syncEnabled: true });
});
afterEach(async () => {
  syncService.cancelPendingBackgroundSync();
  await closeVault();
  vi.restoreAllMocks();
  notes.set([]);
});

describe.each(['with Web Locks', 'without them'])('%s, joining an account', browser => {
  beforeEach(() => {
    tabs = browser === 'with Web Locks' ? new FakeLocks() : undefined;
    vi.stubGlobal('navigator', { onLine: true, locks: tabs });
  });

  it.each([['a sync', false], ['"Sync all"', true]])('has to wait while %s hears that a note was taken', async (_what, all) => {
    const note = await noteService.createNote('mine');
    let joined: unknown;
    serveToday({ push: async () => { joined = await alone(join); } });
    expect(await syncService.syncNow(all)).toEqual({ success: true });
    expect(joined).toBe('taken');
    expect((await getDB().get(STORES.NOTES, note.id))?.needsSync).toBe(false);

    expect(await syncRepository.isJoined()).toBe(false);
    await alone(join);
    expect(await syncRepository.isJoined()).toBe(true);
  });

  it('has to wait while a pull is answered that deletes a note', async () => {
    const note = await noteService.createNote('mine');
    serveToday();
    await syncService.syncNow();
    let joined: unknown;
    serveToday({ pull: async () => { joined = await alone(join); return { deletions: [{ id: note.id, deletedAt: NOW }] }; } });
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(joined).toBe('taken');
    expect(await noteService.getNote(note.id)).toBeNull();
  });

  it('has to wait for a sync that was taken for stuck, until it really ends', async () => {
    let letGo = () => {};
    const hanging = new Promise<void>(resolve => { letGo = resolve; });
    serveToday({ pull: () => hanging });
    const first = syncService.syncNow();
    await vi.waitFor(() => expect(paths()).toContain('/api/v1/sync/pull'));

    vi.setSystemTime(new Date(Date.parse(NOW) + 10 * 60 * 1000));
    serveToday();
    expect(await syncService.syncNow()).toEqual({ success: true }); // Which nothing holds up
    expect(await alone(join)).toBe('taken');

    letGo();
    await first;
    await alone(join);
    expect(await syncRepository.isJoined()).toBe(true);
  });

  it('has to wait while a missing file is fetched', async () => {
    const file = JSON.stringify(await cryptoService.encryptBinary(new TextEncoder().encode('hello').buffer as ArrayBuffer, requireMasterKey()));
    let joined: unknown;
    serveToday({ file: async () => {
      joined = await alone(join);
      return { id: ID(50), data: arrayBufferToBase64(new TextEncoder().encode(file).buffer as ArrayBuffer) };
    } });
    expect(await repairAttachment(ID(50))).toBe('repaired');
    expect(joined).toBe('taken');
  });

  it('keeps today\'s sync and its files out, which the person sees at once', async () => {
    const note = await noteService.createNote('mine');
    serveToday();
    await alone(async () => {
      expect(await syncService.syncNow()).toEqual(inProgress);
      expect(get(isSyncing)).toBe(false);
      expect(get(syncProgress)).toEqual({ total: 0, completed: 0 });
      expect(await repairAttachment(ID(50))).toBe('failed');
      expect(paths()).toEqual([]);
      await join();
    });
    // Nothing of version 1 has touched the note, so the account gets it
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(paths().filter(path => /^\/api\/v1\/sync\/(pu|att)/.test(path))).toEqual([]);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
  });
});

describe('with a second tab,', () => {
  let locks: FakeLocks;
  const NAME = 'jottery-sealed-sync:jottery';
  beforeEach(() => {
    locks = new FakeLocks();
    vi.stubGlobal('navigator', { onLine: true, locks });
  });

  it('both sync at once as they always could, and an account can\'t be joined in either', async () => {
    locks.held = [{ name: NAME, mode: 'shared' }]; // However long that takes
    serveToday({ pull: async () => { expect(locks.held).toHaveLength(2); } });
    expect(await alone(join)).toBe('taken');
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(paths()).toContain('/api/v1/sync/pull');
    expect(locks.held).toHaveLength(1);
    expect(await alone(join)).toBe('taken');
  });

  it('nothing is asked of version 1 while an account is joined there', async () => {
    locks.held = [{ name: NAME, mode: 'exclusive' }];
    serveToday();
    expect(await syncService.syncNow()).toEqual(inProgress);
    expect(get(isSyncing)).toBe(false);
    expect(await repairAttachment(ID(50))).toBe('failed');
    expect(paths()).toEqual([]);
  });

  it('another notebook of the same site, which is a vault of its own, holds up nothing', async () => {
    locks.held = [{ name: 'jottery-sealed-sync:jottery-recipes', mode: 'exclusive' }];
    serveToday();
    expect(await syncService.syncNow()).toEqual({ success: true });
    await alone(join);
    expect(await syncRepository.isJoined()).toBe(true);

    vi.stubGlobal('location', { pathname: '/recipes' });
    expect(await alone(async () => 'ran')).toBe('taken');
  });

  it('a sync goes the new way if an account was joined just before its turn', async () => {
    const note = await noteService.createNote('mine');
    locks.meanwhile = async () => { locks.meanwhile = undefined; await join(); };
    serveToday();
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(paths().filter(path => path.startsWith('/api/v1/sync/pu'))).toEqual([]);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
  });

  it('so does the fetching of a file', async () => {
    locks.meanwhile = async () => { locks.meanwhile = undefined; await join(); };
    serveToday();
    await repairAttachment(ID(50));
    expect(paths().filter(path => path.startsWith('/api/v1/'))).toEqual([]);
    expect(paths()).toContain('/api/v2/vault');
  });
});

describe('a sync that this device disconnects in the middle of', () => {
  const metadata = () => syncRepository.getMetadata();
  /** As the last thing that a sealed sync does, when nothing asks any more whether it has left */
  const afterPull = (act: () => Promise<void>) => {
    const read = syncRepository.getHeldBack.bind(syncRepository);
    vi.spyOn(syncRepository, 'getHeldBack').mockImplementation(async () => {
      const held = await read();
      if (paths().includes('/api/v2/sync/pull')) await act();
      return held;
    });
  };
  /** Another server, by the same steps as in the app */
  const connect = async () => syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: OTHER_SERVER, userId: ID(910), clientId: ID(911),
    apiKey: JSON.stringify(await cryptoService.encryptText('another key', requireMasterKey())),
  });

  describe.each([
    ['and that is all', async () => {}, () => null],
    ['and connects again', async () => { await connect(); }, () => expect.objectContaining({ syncEndpoint: OTHER_SERVER })],
  ])('%s', (_what, then, left) => {
    const expectNothingOfIt = async () => {
      const stored = await metadata();
      expect(stored).toEqual(left());
      for (const field of ['lastSyncAt', 'lastPullAt', 'lastPushAt', 'pullCursor', 'cursorFullPullDone'] as const) expect(stored?.[field]).toBeUndefined();
    };

    it.each(['push', 'pull'] as const)('today, at a %s, leaves no time and no cursor for the next account', async at => {
      await noteService.createNote('mine');
      serveToday({ [at]: async () => { await syncRepository.clearAll(); await then(); } });
      await syncService.syncNow();
      await expectNothingOfIt();
    });

    it('in a sealed account, after its pull, leaves none either', async () => {
      await join();
      afterPull(async () => { await syncRepository.clearAll(); await then(); });
      await syncService.syncNow();
      await expectNothingOfIt();
    });
  });

  it('in a sealed account, to join it again, leaves none for the new joining', async () => {
    await join();
    afterPull(async () => { await syncRepository.leave(); await join(); });
    await syncService.syncNow();
    expect((await metadata())?.lastSyncAt).toBeUndefined();

    vi.restoreAllMocks();
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect((await metadata())?.lastSyncAt).toBe(NOW);
  });
});
