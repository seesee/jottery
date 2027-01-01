/** Today's sync with an account that this device leaves in the middle of it: nothing more is stored of that account, or asked of it */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { closeVault, encrypt, ID, joinedVault, NOW, type JoinedVault } from '../../test/sealedVault';
import { OTHER_PASSWORD, OTHER_SERVER as OTHER, PASSWORD } from '../../test/secrets';
import { inboxItems, notes, settings } from '../stores/appStore';
import type { Note, NoteSyncMetadata, SyncPushRequest } from '../types';
import { attachmentService } from './attachmentService';
import * as authService from './authService';
import { getDB, STORES } from './db';
import { changePassword, ensureServerWrappedKey, initialize } from './initService';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';

const HASH = (c: string) => `${c.repeat(43)}=`;
let vault: JoinedVault;

beforeEach(async () => {
  vault = await joinedVault();
  await syncRepository.leave();
  settings.set({ ...get(settings), syncEnabled: true });
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
});
afterEach(async () => {
  syncService.cancelPendingBackgroundSync();
  await closeVault();
  vi.restoreAllMocks();
  notes.set([]);
  inboxItems.set([]);
});

const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const isPush = ({ path }: FakeRequest) => path === '/api/v1/sync/push';
const isPull = ({ path }: FakeRequest) => path === '/api/v1/sync/pull';
const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const stateOf = (id: string) => syncRepository.getNoteSyncMetadata(id);
const remote = async (id: string, over: object = {}) => ({
  id, createdAt: NOW, modifiedAt: '2027-01-05T02:00:00.000Z', content: await encrypt('of the old account'), tags: [], attachments: [], pinned: false,
  archived: false, deleted: false, version: 2, contentHash: HASH('b'), parentHash: HASH('c'), hashChain: [HASH('b'), HASH('c')], ...over,
});

/** A server of version 1. What an answer is made from can do something first */
function serve(answers: { push?: (body: SyncPushRequest) => unknown; pull?: () => unknown } = {}): void {
  vault.server.requests = [];
  vault.server.before = async request => {
    if (isPush(request)) {
      const body = request.body as SyncPushRequest;
      const answer = await answers.push?.(body);
      if (answer instanceof Response) return answer;
      return json({ accepted: body.notes.map(({ id }) => ({ id, syncedAt: NOW, serverVersion: 1 })), rejected: [], ...answer as object });
    }
    if (isPull(request)) return json({ notes: [], attachments: [], versions: [], syncedAt: NOW, nextCursor: 'c1', ...await answers.pull?.() as object });
    return undefined;
  };
}

const connectElsewhere = async () => {
  await syncRepository.updateMetadata({ syncEnabled: true, syncEndpoint: OTHER, userId: ID(910), clientId: ID(911), apiKey: await encrypt('another key') });
};

describe.each([
  ['and that is all', async () => {}],
  ['and connects to another account', connectElsewhere],
])('a device that disconnects %s', (_what, then) => {
  const leave = async () => {
    await syncRepository.clearAll();
    await then();
  };
  const rowsOfNotes = async () => (await getDB().getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[]).filter(({ noteId }) => noteId);

  it('as notes are taken keeps them unsent for the next account, and asks nothing more', async () => {
    const note = await noteService.createNote('mine');
    serve({ push: leave, pull: async () => ({ notes: [await remote(ID(1))] }) });
    expect(await syncService.syncNow()).toEqual({ success: false });
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true });
    expect((await noteOf(note.id))!.syncedAt).toBeUndefined();
    expect(await rowsOfNotes()).toEqual([]);
    expect(vault.server.requests.filter(isPull)).toEqual([]);
  });

  it('as a note is refused for another copy is asked nothing about it', async () => {
    const note = await noteService.createNote('mine');
    serve({
      push: async () => {
        await leave();
        return { accepted: [], rejected: [{ id: note.id, reason: 'conflict', serverContent: await encrypt('theirs'), serverTags: [], serverModifiedAt: NOW, serverVersion: 3, serverContentHash: HASH('b') }] };
      },
    });
    await syncService.syncNow();
    expect(await stateOf(note.id)).toBeNull();
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true });
  });

  it('as a note is refused altogether has no error stored for it', async () => {
    const note = await noteService.createNote('mine');
    serve({ push: async () => { await leave(); return json({ error: 'no' }, 413); } });
    await syncService.syncNow();
    expect(await stateOf(note.id)).toBeNull();
    expect(vault.server.requests.filter(isPush)).toHaveLength(1);
  });

  it('as a deletion is taken still has it to send', async () => {
    const note = await noteService.createNote('mine');
    serve();
    await syncService.syncNow();
    await noteService.permanentlyDeleteNote(note.id);
    const other = await noteService.createNote('other');
    serve({ push: leave });
    await syncService.syncNow();
    expect((await noteRepository.getPendingDeletions()).map(({ id }) => id)).toEqual([note.id]);
    expect(await noteOf(other.id)).toMatchObject({ needsSync: true });
    expect(vault.server.requests.filter(isPush)).toHaveLength(1);
  });

  it('as a search is taken still has it to send', async () => {
    const search = await savedSearches.create('Work', '#work');
    serve({ push: leave });
    await syncService.syncNow();
    expect(await getDB().get(STORES.SAVED_SEARCHES, search.id)).toMatchObject({ needsSync: true });
  });

  it('as files are found missing owes that account none', async () => {
    const file = await attachmentService.addAttachment(new File(['x'], 'a.txt', { type: 'text/plain' }));
    const note = await noteService.createNote('mine', [], { attachments: [file] });
    serve({ push: () => ({ attachmentWarnings: [{ noteId: note.id, attachmentIds: [file.id] }] }) });
    const lists = vi.spyOn(syncRepository, 'oweAttachments');
    // As the notes of the last batch are stored
    const amend = noteRepository.amendWithSyncState.bind(noteRepository);
    vi.spyOn(noteRepository, 'amendWithSyncState').mockImplementationOnce(async (...args) => { await amend(...args); await leave(); });
    await syncService.syncNow();
    expect(lists).not.toHaveBeenCalled();
    expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
    expect(vault.server.requests.filter(isPush)).toHaveLength(1);
  });

  it('as a page is on its way stores nothing of it, and asks for no other', async () => {
    const mine = await noteService.createNote('mine');
    serve();
    await syncService.syncNow();
    const before = await noteOf(mine.id);
    serve({
      pull: async () => {
        await leave();
        return {
          notes: [await remote(ID(1))], attachments: [{ id: ID(2), data: btoa('x') }],
          versions: [{ versionKey: `${mine.id}:7`, noteId: mine.id, version: 7, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [], reason: 'sync', contentHash: HASH('v') }],
          savedSearches: [{ id: ID(3), name: await encrypt('n'), query: await encrypt('q'), order: 1, createdAt: NOW, modifiedAt: NOW, deleted: false, version: 1 }],
          deletions: [{ id: mine.id, deletedAt: NOW }], hasMore: true,
          inboxItems: [{ id: ID(4), content: 'hello', createdAt: NOW, source: 'web' }],
        };
      },
    });
    expect(await syncService.syncNow()).toEqual({ success: false });
    expect(await noteOf(mine.id)).toEqual(before);
    expect(await getDB().getAllKeys(STORES.NOTES)).toEqual([mine.id]);
    expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([]);
    expect(await getDB().getAllKeys(STORES.SAVED_SEARCHES)).toEqual([]);
    expect(await getDB().getAllKeys(STORES.NOTE_VERSIONS)).not.toContain(`${mine.id}:7`);
    expect(get(inboxItems)).toEqual([]);
    expect(vault.server.requests.filter(isPull)).toHaveLength(1);
  });

  it('in the middle of a page stores no more of it, and shows what it had stored', async () => {
    serve({ pull: async () => ({ notes: [await remote(ID(1)), await remote(ID(2))], deletions: [] }) });
    const update = syncRepository.updateNoteSyncMetadata.bind(syncRepository);
    vi.spyOn(syncRepository, 'updateNoteSyncMetadata').mockImplementationOnce(async (...args) => { await update(...args); await leave(); });
    await syncService.syncNow();
    expect(await getDB().getAllKeys(STORES.NOTES)).toEqual([ID(1)]);
    expect(get(notes).map(({ id }) => id)).toEqual([ID(1)]);
  });

  it('as the server\'s key is looked at marks nothing about the key of the next account', async () => {
    for (const existing of [null, { blob: 'not ours', kdfVersion: 1, kdfIterations: 1, updatedAt: NOW }]) {
      await syncRepository.clearAll();
      await syncRepository.updateMetadata({
        syncEnabled: true, syncEndpoint: vault.account.endpoint, userId: ID(900), clientId: ID(901), apiKey: await encrypt('key'), lastSyncAt: NOW,
      });
      vi.spyOn(authService.authService, 'getWrappedKey').mockResolvedValue(existing as never);
      vi.spyOn(authService.authService, 'putWrappedKey').mockImplementation(async () => { await leave(); return undefined as never; });
      await ensureServerWrappedKey(PASSWORD);
      const stored = await syncRepository.getMetadata();
      expect(stored?.serverKeyVerified).toBeUndefined();
      expect(stored?.serverKeyStale).toBeUndefined();
      if (then !== connectElsewhere) expect(stored).toBeNull();
    }
  });

  it('as a new password is on its way to the server owes the next account nothing', async () => {
    await initialize(PASSWORD);
    await syncRepository.updateMetadata({ apiKey: await encrypt('key') });
    vi.spyOn(authService.authService, 'putWrappedKey').mockImplementationOnce(async () => { await leave(); throw new TypeError('lost'); });
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    const stored = await syncRepository.getMetadata();
    expect(stored?.serverKeyStale).toBeUndefined();
    if (then !== connectElsewhere) return expect(stored).toBeNull();

    // Or the next unlock would put this password in the place of the one that another device gave that account
    vi.spyOn(authService.authService, 'getWrappedKey').mockResolvedValue({ blob: 'not ours', kdfVersion: 1, kdfIterations: 1, updatedAt: NOW } as never);
    const put = vi.spyOn(authService.authService, 'putWrappedKey').mockResolvedValue(undefined as never);
    put.mockClear();
    await ensureServerWrappedKey(OTHER_PASSWORD);
    expect(put).not.toHaveBeenCalled();
  });
});

it('a new password that can\'t be sent is still owed to the account that is there', async () => {
  await initialize(PASSWORD);
  await syncRepository.updateMetadata({ apiKey: await encrypt('key') });
  vi.spyOn(authService.authService, 'putWrappedKey').mockRejectedValueOnce(new TypeError('lost'));
  expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
  expect(await syncRepository.getMetadata()).toMatchObject({ serverKeyStale: true });
});

it('an account that is still there gets every answer stored, as always', async () => {
  const note = await noteService.createNote('mine');
  serve({ pull: async () => ({ notes: [await remote(ID(1))] }) });
  expect(await syncService.syncNow()).toEqual({ success: true });
  expect(await noteOf(note.id)).toMatchObject({ needsSync: false });
  expect(await noteOf(ID(1))).toBeDefined();
});
