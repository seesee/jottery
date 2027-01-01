/**
 * docs/sync-protocol.md, as a client must follow it: the pull cursor, authoritative
 * attachment lists and refused deletions, against both a server that has them and
 * one that doesn't. Released servers stay in service, so neither is a special case.
 */
import { describe, it, expect, beforeEach, afterEach, beforeAll, afterAll, vi } from 'vitest';

// The message key is what matters here, not its translation, and any names put into it
vi.mock('svelte-i18n', async importOriginal => ({
  ...await importOriginal<object>(),
  _: {
    subscribe: (run: (format: (key: string, options?: { values?: { names?: string } }) => string) => void) => {
      run((key, options) => options?.values?.names ? `${key}: ${options.values.names}` : key);
      return () => undefined;
    },
  },
}));

import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { get } from 'svelte/store';
import { syncService } from './syncService';
import { acceptedTokenOf, isUnsent, syncRepository } from './syncRepository';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { versionRepository } from './versionRepository';
import { attachmentRepository } from './attachmentRepository';
import { attachmentService } from './attachmentService';
import {
  getConflictInfo, getConflicts, resolveKeepBoth, resolveKeepMine, resolveKeepServer, resolveMerge, storeConflict,
} from './conflictService';
import { closeDB, initDB } from './db';
import { keyManager } from './keyManager';
import { getDB, STORES } from './db';
import { cryptoService } from './crypto';
import { decryptTags } from './tagConversionService';
import { outOfStep, rejectedRemoteRecords, resetVaultHealth } from './vaultHealthService';
import { openInTab } from '../../test/editorTab';
import { initTestDB, cleanupTestDB, createTestNote } from '../../test/db-utils';
import { OTHER_SERVER, SERVER as ENDPOINT } from '../../test/secrets';
import { inboxItems, isLocked, isLocking, notes as appNotes, settings } from '../stores/appStore';
import { registerPendingSave } from '../utils/pendingSave';
import { toast } from '../utils/toast.svelte';
import { DEFAULT_SETTINGS } from '../types';
import type { Note, NoteVersion, SyncNote, SyncPullRequest, SyncPullResponse, SyncPushRequest, SyncPushResponse } from '../types';

const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const NOW = '2026-11-05T01:02:03.000Z';
const LATER = '2026-11-05T02:00:00.000Z';
const HASH = (c: string) => c.repeat(43) + '=';

const server = setupServer();

type PullResponse = Partial<SyncPullResponse> & { nextCursor?: unknown };
type PushResponse = Partial<SyncPushResponse> & Record<string, unknown>;

describe('sync protocol', () => {
  let masterKey: CryptoKey;
  /** Every pull request the server received, in order */
  let pulls: SyncPullRequest[];
  let pushes: SyncPushRequest[];

  beforeAll(() => server.listen({ onUnhandledFrame: 'error' }));
  afterAll(() => server.close());

  beforeEach(async () => {
    masterKey = (await initTestDB()).masterKey;
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    settings.set({ ...DEFAULT_SETTINGS, syncEnabled: true });
    server.resetHandlers();
    pulls = [];
    pushes = [];
    inboxItems.set([]);

    await syncRepository.updateMetadata({
      apiKey: JSON.stringify(await cryptoService.encryptText('key', masterKey)),
      clientId: 'client',
      syncEnabled: true,
      syncEndpoint: ENDPOINT,
    });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    settings.set(DEFAULT_SETTINGS);
    await cleanupTestDB();
  });

  const encrypted = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, masterKey));

  async function remoteNote(n: number, overrides: Record<string, unknown> = {}): Promise<SyncNote> {
    return {
      id: ID(n), createdAt: NOW, modifiedAt: LATER, content: await encrypted(`remote ${n}`), tags: [], attachments: [],
      pinned: false, archived: false, deleted: false, version: 2,
      contentHash: HASH('b'), parentHash: HASH('c'), hashChain: [HASH('b'), HASH('c')], ...overrides,
    } as SyncNote;
  }

  /** The server: `pull` sees each request and says what comes back */
  function serve(
    pull: (request: SyncPullRequest, index: number) => PullResponse,
    push?: (request: SyncPushRequest) => PushResponse | Promise<PushResponse>,
  ) {
    server.use(
      http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW, version: '1', pendingNotes: 0, totalNotes: 0 })),
      http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
        const body = await request.json() as SyncPushRequest;
        pushes.push(body);
        return HttpResponse.json({ accepted: [], rejected: [], ...await push?.(body) });
      }),
      http.post(`${ENDPOINT}/api/v1/sync/pull`, async ({ request }) => {
        const body = await request.json() as SyncPullRequest;
        pulls.push(body);
        return HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW, ...pull(body, pulls.length - 1) });
      }),
    );
  }

  const metadata = () => syncRepository.getMetadata();

  /** A device that has pulled before and already moved to the cursor */
  const onCursor = (cursor: string) => syncRepository.updateMetadata({ lastSyncAt: NOW, pullCursor: cursor, cursorFullPullDone: true });

  // For sealed sync, which will build on what version 1's sync left behind
  describe('the last accepted hash of a note', () => {
    const reply: { push: (request: SyncPushRequest) => Response } = { push: () => HttpResponse.json({ accepted: [], rejected: [] }) };
    const accepts = (request: SyncPushRequest) => HttpResponse.json({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW })), rejected: [] });
    const refusesNote = (status: number) => () => new HttpResponse('refused', { status });

    const stateOf = async (id: string) => (await syncRepository.getNoteSyncMetadata(id)) ?? undefined;
    const accepted = async (id: string) => acceptedTokenOf((await noteRepository.getById(id))!, await stateOf(id));
    const unsent = async (id: string) => isUnsent((await noteRepository.getById(id))!, await stateOf(id));
    const hashOf = async (id: string) => (await noteRepository.getById(id))!.contentHash!;

    /** A note the server took, then edited here and refused as a conflict */
    async function noteInConflict(): Promise<{ id: string; base: string; refused: string }> {
      serve(() => ({}));
      server.use(http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
        const body = await request.json() as SyncPushRequest;
        pushes.push(body);
        return reply.push(body);
      }));
      const { id } = await noteService.createNote('base', ['tag']);
      reply.push = accepts;
      await syncService.syncNow();
      const base = await hashOf(id);
      expect(await accepted(id)).toBe(base);

      await noteService.updateNote(id, { content: 'mine' });
      const refused = await hashOf(id);
      const serverContent = await encrypted('theirs');
      reply.push = () => HttpResponse.json({ accepted: [], rejected: [{
        id, reason: 'conflict', serverModifiedAt: LATER, serverContent, serverTags: [], serverVersion: 3, serverAttachments: [],
        serverPinned: false, serverContentHash: HASH('s'), serverHashChain: [HASH('s'), base], ancestorHash: base,
      }] });
      await syncService.syncNow();
      expect((await stateOf(id))?.lastSyncStatus).toBe('conflict');
      expect(await accepted(id)).toBe(base);
      return { id, base, refused };
    }

    it.each([400, 413])('is not a refused one, once a later push of the note alone gets %i', async status => {
      const { id, base, refused } = await noteInConflict();
      await noteService.updateNote(id, { content: 'mine again' });
      reply.push = refusesNote(status);
      await syncService.syncNow();

      expect(await stateOf(id)).toMatchObject({ lastSyncStatus: 'conflict', conflictData: { serverContentHash: HASH('s') } });
      expect((await noteRepository.getById(id))!.serverHash).toBe(refused);
      expect(await accepted(id)).toBe(base);
      expect(await unsent(id)).toBe(true);
    });

    it('is not a refused one, once the tags of the note can\'t be read', async () => {
      const { id, base } = await noteInConflict();
      await noteService.updateNote(id, { content: 'mine again' });
      await noteRepository.amend(id, note => { note.tags = ['{"ciphertext":"AAAA","iv":"AAAAAAAAAAAAAAAA"}']; });
      await syncService.syncNow();

      expect(await stateOf(id)).toMatchObject({ lastSyncStatus: 'conflict', errorMessage: 'Tags could not be read' });
      expect(await accepted(id)).toBe(base);
    });

    it('knows that a note in a conflict is unsent, though a full push of it failed and nothing else says so', async () => {
      const { id, base } = await noteInConflict();
      reply.push = refusesNote(413);
      await syncService.syncNow(true);

      expect((await stateOf(id))?.lastSyncStatus).toBe('conflict');
      expect((await noteRepository.getById(id))!.needsSync).toBe(false);
      expect(await unsent(id)).toBe(true);
      expect(await accepted(id)).toBe(base);
    });

    it('is the note\'s own once the server takes it, which settles a conflict', async () => {
      const { id } = await noteInConflict();
      await noteService.updateNote(id, { content: 'mine again' });
      reply.push = accepts;
      await syncService.syncNow();

      expect(await stateOf(id)).toMatchObject({ lastSyncStatus: 'synced', conflictData: undefined });
      const taken = await hashOf(id);
      expect([await unsent(id), await accepted(id)]).toEqual([false, taken]);
      await noteService.updateNote(id, { content: 'later' });
      expect([await unsent(id), await accepted(id)]).toEqual([true, taken]);

      reply.push = refusesNote(413);
      await syncService.syncNow();
      expect((await stateOf(id))?.lastSyncStatus).toBe('error');
      expect([await unsent(id), await accepted(id)]).toEqual([true, taken]);
    });

    it.each(['text', 'text that cannot be read'])('keeps the server\'s side in history when a push settles its conflict: %s', async kind => {
      const { id } = await noteInConflict();
      if (kind !== 'text') {
        const { conflictData } = (await stateOf(id))!;
        await syncRepository.updateNoteSyncMetadata(id, { conflictData: { ...conflictData!, serverContent: '{"ciphertext":"AAAA","iv":"AAAA"}' } });
      }
      await noteService.updateNote(id, { content: 'mine again' });
      // As after a deletion made elsewhere, which this note is later than
      reply.push = accepts;
      await syncService.syncNow();

      expect(await stateOf(id)).toMatchObject({ lastSyncStatus: 'synced', conflictData: undefined });
      const versions = await versionRepository.getVersionsForNote(id);
      const texts = await Promise.all(versions.map(({ content }) => cryptoService.decryptText(JSON.parse(content), masterKey).catch(() => 'unreadable')));
      expect(texts.filter(text => text === 'theirs')).toHaveLength(kind === 'text' ? 1 : 0);
      expect(texts).not.toContain('unreadable');

      const note = (await noteRepository.getById(id))!;
      expect(await cryptoService.decryptText(JSON.parse(note.content), masterKey)).toBe('mine again');
      expect(versions.map(({ version }) => version)).not.toContain(note.version);
      expect(note.needsSync).toBe(false);

      // Once only
      await syncService.syncNow();
      expect(await versionRepository.getVersionsForNote(id)).toHaveLength(versions.length);
    });

    it.each<[string, (id: string) => Promise<unknown>]>([
      ['refused', async () => {}],
      ['refused and edited again', id => noteService.updateNote(id, { content: 'mine again' })],
      ['refused and binned', id => noteService.deleteNote(id)],
    ])('is still known once the device has disconnected, of a note that was %s', async (_what, change) => {
      const { id, base } = await noteInConflict();
      await change(id);
      expect(await accepted(id)).toBe(base);
      const backedUp = (await noteRepository.getAllForBackup()).find(note => note.id === id)!;
      expect([isUnsent(backedUp), acceptedTokenOf(backedUp)]).toEqual([true, base]);

      await syncRepository.clearAll();

      expect([await stateOf(id), await unsent(id), await accepted(id)]).toEqual([undefined, true, base]);
    });

    it('is the note\'s own once the conflict is resolved and sent', async () => {
      const { id } = await noteInConflict();
      await resolveKeepMine(id);
      expect(await stateOf(id)).toMatchObject({ lastSyncStatus: 'pending', conflictData: undefined });
      reply.push = accepts;
      await syncService.syncNow();
      expect(await accepted(id)).toBe(await hashOf(id));
    });
  });

  describe('a note typed in from two tabs', () => {
    const accepts = (request: SyncPushRequest) => ({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW })), rejected: [] });
    const stored = async (id: string) => (await noteRepository.getById(id))!;
    const textOf = async (id: string) => (await noteService.getNote(id))?.content;

    /** What the second tab typed is saved over the first's, which becomes the other side of a conflict */
    async function twoTabs(id: string) {
      const loaded = (await noteService.getNote(id))!;
      const [first, second] = [openInTab(loaded), openInTab(loaded)];
      await first.save('typed in the first');
      const { contentHash } = await stored(id);
      expect(await second.save('typed in the second')).toMatchObject({ conflict: true });
      return contentHash!;
    }

    it.each([['a server had', true], ['no server had', false]])('sends the first\'s text if that is the one kept, in a note %s', async (_what, isSent) => {
      serve(() => ({}), accepts);
      const { id } = await noteService.createNote('base', []);
      if (isSent) await syncService.syncNow();
      const { contentHash: base } = await stored(id);
      const firstHash = await twoTabs(id);

      await resolveKeepServer(id);

      const kept = await stored(id);
      expect(kept).toMatchObject({ needsSync: true, contentHash: firstHash, serverHash: isSent ? base : undefined });
      expect((await syncRepository.getNoteSyncMetadata(id))).toMatchObject({ lastSyncStatus: 'pending', conflictData: undefined });
      pushes = [];
      await syncService.syncNow();
      expect(pushes.flatMap(push => push.notes)).toMatchObject([{ id, content: kept.content, contentHash: firstHash, hashChain: expect.arrayContaining([base]) }]);
      expect([await textOf(id), (await stored(id)).needsSync]).toEqual(['typed in the first', false]);
    });

    it('does not lose the first\'s text to a change made on another device', async () => {
      serve(() => ({}), accepts);
      const { id } = await noteService.createNote('base', []);
      await syncService.syncNow();
      const { contentHash: base } = await stored(id);
      await twoTabs(id);
      await resolveKeepServer(id);

      const theirs = { ...await remoteNote(1, { hashChain: [HASH('b'), base] }), id };
      serve(() => ({ notes: [theirs] }), () => ({ rejected: [{
        id, reason: 'conflict', serverModifiedAt: LATER, serverContent: theirs.content, serverTags: [], serverVersion: 2, serverAttachments: [],
        serverPinned: false, serverContentHash: HASH('b'), serverHashChain: [HASH('b'), base!], ancestorHash: base,
      }] }));
      await syncService.syncNow();

      expect(await textOf(id)).toBe('typed in the first');
      expect((await syncRepository.getNoteSyncMetadata(id))?.lastSyncStatus).toBe('conflict');
    });

    it('has nothing to send if a pulled copy is the one kept', async () => {
      serve(() => ({}), accepts);
      const { id } = await noteService.createNote('base', []);
      await syncService.syncNow();
      const tab = openInTab((await noteService.getNote(id))!);
      const theirs = { ...await remoteNote(1, { hashChain: [HASH('b'), (await stored(id)).contentHash] }), id };
      serve(() => ({ notes: [theirs] }), accepts);
      await syncService.syncNow();
      expect(await tab.save('typed')).toMatchObject({ conflict: true });

      await resolveKeepServer(id);
      pushes = [];
      serve(() => ({}), accepts);
      await syncService.syncNow();

      expect(await textOf(id)).toBe('remote 1');
      expect((await stored(id)).needsSync).toBe(false);
      expect(pushes.flatMap(push => push.notes)).toEqual([]);
    });
  });

  describe('a note in a conflict whose next push is refused', () => {
    /** What the server does, for each test to set */
    let onPush: (request: SyncPushRequest) => Response | Promise<Response>;
    let onPull: () => Response;
    /** The server's side of the conflict */
    let theirs: SyncNote;

    const pushAnswer = (answer: PushResponse) => HttpResponse.json({ accepted: [], rejected: [], ...answer });
    const pullAnswer = (answer: PullResponse) => HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW, ...answer });
    const accept = (request: SyncPushRequest) => pushAnswer({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW, serverVersion: 1 })) });
    const refuse = (status: number) => () => new HttpResponse('refused', { status });
    /** The server has its own version of each note, which wasn't built on what was sent */
    const reject = (request: SyncPushRequest) => pushAnswer({ rejected: request.notes.map(({ id }) => ({
      id, reason: 'conflict', serverModifiedAt: LATER, serverContent: theirs.content, serverTags: [], serverVersion: 2, serverAttachments: [],
      serverPinned: false, serverContentHash: HASH('s'), serverParentHash: theirs.parentHash, serverHashChain: theirs.hashChain,
      ancestorHash: theirs.parentHash!,
    })) });
    const state = async (id: string) => (await syncRepository.getNoteSyncMetadata(id))!;
    const textOf = async (id: string) => (await noteService.getNote(id))?.content;

    /** A note both sides changed: the server refused the push, and the person hasn't chosen yet */
    async function noteInConflict(): Promise<string> {
      serve(() => ({}));
      server.use(
        http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
          const body = await request.json() as SyncPushRequest;
          pushes.push(body);
          return onPush(body);
        }),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, () => onPull()),
      );
      onPush = accept;
      onPull = () => pullAnswer({});
      const { id } = await noteService.createNote('base', ['tag']);
      await syncService.syncNow();
      const base = (await noteRepository.getById(id))!.contentHash!;

      await noteService.updateNote(id, { content: 'mine' });
      theirs = await remoteNote(1, {
        id, content: await encrypted('theirs'), contentHash: HASH('s'), parentHash: base, hashChain: [HASH('s'), base],
      });
      onPush = reject;
      await syncService.syncNow();
      expect(await state(id)).toMatchObject({ lastSyncStatus: 'conflict' });
      expect((await noteRepository.getById(id))!.needsSync).toBe(false);
      return id;
    }

    /** Another tab of the app: the same storage, and a sync of its own */
    const anotherTab = () => new (syncService.constructor as new () => typeof syncService)();

    async function reconnect(endpoint = ENDPOINT): Promise<void> {
      server.use(http.delete(`${ENDPOINT}/api/v1/sync/device`, () => new HttpResponse(null, { status: 204 })));
      await syncService.disconnect();
      await syncRepository.updateMetadata({
        apiKey: JSON.stringify(await cryptoService.encryptText('new key', masterKey)),
        clientId: 'again', syncEnabled: true, syncEndpoint: endpoint,
      });
      settings.set({ ...DEFAULT_SETTINGS, syncEnabled: true });
    }

    async function expectStillInConflict(id: string): Promise<void> {
      expect(await textOf(id)).toBe('mine');
      expect(await getConflicts()).toEqual([id]);
      expect(await syncRepository.getConflictCount()).toBe(1);
      expect(await getConflictInfo(id)).toMatchObject({ localNote: { id }, serverContent: 'theirs' });
    }

    /** As versions up to 1.6.2 left it, with nothing else to say that the note is unsent */
    const asLeftByOldVersions = (id: string) =>
      syncRepository.updateNoteSyncMetadata(id, { lastSyncStatus: 'error', errorMessage: 'refused' });

    const unreadableTags = (id: string) =>
      noteRepository.amend(id, note => { note.tags = ['{"ciphertext":"AAAA","iv":"AAAAAAAAAAAAAAAA"}']; });

    it.each([400, 413])('keeps its text when a full sync gets %i for it and then pulls the server\'s copy', async status => {
      const id = await noteInConflict();
      const reported = vi.spyOn(toast, 'error');
      onPush = refuse(status);
      onPull = () => pullAnswer({ notes: [theirs] });

      await syncService.syncNow(true);

      expect(pushes.at(-1)!.notes.map(note => note.id)).toEqual([id]);
      await expectStillInConflict(id);
      expect(reported).toHaveBeenCalledWith('sync.notesRefused');
      expect((await state(id)).errorMessage).toContain(String(status === 413 ? 'large' : 'refused'));
      reported.mockRestore();
    });

    it('keeps its text when its tags can\'t be read, which the push finds out', async () => {
      const id = await noteInConflict();
      await unreadableTags(id);
      onPull = () => pullAnswer({ notes: [theirs] });
      const sent = pushes.length;

      await syncService.syncNow(true);

      expect(pushes).toHaveLength(sent);
      expect((await noteRepository.getById(id))!.contentHash).not.toBe(HASH('s'));
      expect(await state(id)).toMatchObject({
        lastSyncStatus: 'conflict', errorMessage: 'Tags could not be read', conflictData: { serverContentHash: HASH('s') },
      });
    });

    it('takes up a newer copy of the server\'s side', async () => {
      const id = await noteInConflict();
      onPush = refuse(413);
      const newer = { ...theirs, content: await encrypted('theirs, later'), contentHash: HASH('t'), parentHash: HASH('s'), hashChain: [HASH('t'), ...theirs.hashChain!] };
      onPull = () => pullAnswer({ notes: [newer] });

      await syncService.syncNow(true);

      expect(await getConflictInfo(id)).toMatchObject({ localNote: { id }, serverContent: 'theirs, later' });
      expect(await textOf(id)).toBe('mine');
      expect(await getConflicts()).toEqual([id]);
    });

    it('isn\'t deleted because another device deleted it', async () => {
      const id = await noteInConflict();
      onPush = refuse(413);
      onPull = () => pullAnswer({ deletions: [{ id, deletedAt: LATER }] });

      await syncService.syncNow(true);

      await expectStillInConflict(id);
      expect((await state(id)).conflictData?.serverDeletedAt).toBe(LATER);
    });

    it('keeps its text if the app closes before the pull, and pulls when it opens again', async () => {
      const id = await noteInConflict();
      onPush = refuse(413);
      onPull = () => new HttpResponse('down', { status: 500 });
      await syncService.syncNow(true);
      closeDB();
      await initDB();
      await expectStillInConflict(id);

      onPull = () => pullAnswer({ notes: [theirs] });
      await syncService.syncNow();

      await expectStillInConflict(id);
    });

    describe('in a vault from before this was put right', () => {
      it('is shown as a conflict again, before any sync', async () => {
        const id = await noteInConflict();
        await asLeftByOldVersions(id);
        await expectStillInConflict(id);
      });

      it.each<[string, (id: string) => PullResponse]>([
        ['the server\'s copy', () => ({ notes: [theirs] })],
        ['a deletion', id => ({ deletions: [{ id, deletedAt: LATER }] })],
      ])('keeps its text when %s comes', async (_what, arrives) => {
        const id = await noteInConflict();
        await asLeftByOldVersions(id);
        onPull = () => pullAnswer(arrives(id));

        await syncService.syncNow();

        await expectStillInConflict(id);
      });

      it('has no old conflict raised by a refusal, if a push had settled it', async () => {
        const id = await noteInConflict();
        // Settled, with the data left behind
        await syncRepository.updateNoteSyncMetadata(id, { lastSyncStatus: 'synced' });
        await noteService.updateNote(id, { content: 'later' });
        onPush = refuse(413);

        await syncService.syncNow();

        expect(await state(id)).toMatchObject({ lastSyncStatus: 'error', conflictData: undefined });
        expect(await getConflicts()).toEqual([]);
      });
    });

    it.each<[string, (id: string) => Promise<unknown>, string]>([
      ['this side', resolveKeepMine, 'mine'],
      ['the server\'s', resolveKeepServer, 'theirs'],
    ])('can be settled by keeping %s afterwards', async (_side, resolve, text) => {
      const id = await noteInConflict();
      onPush = refuse(413);
      onPull = () => pullAnswer({ notes: [theirs] });
      await syncService.syncNow(true);

      await resolve(id);
      onPush = accept;
      onPull = () => pullAnswer({}); // it has nothing newer than what it is about to be sent
      await syncService.syncNow(true);

      const pushed = pushes.at(-1)!.notes[0];
      expect(await cryptoService.decryptText(JSON.parse(pushed.content), masterKey)).toBe(text);
      expect(pushed.hashChain).toContain(HASH('s'));
      expect(await textOf(id)).toBe(text);
      expect(await getConflicts()).toEqual([]);
      expect(await state(id)).toMatchObject({ lastSyncStatus: 'synced', conflictData: undefined });
    });

    it('stays in its conflict when it is refused after its batch was split', async () => {
      const id = await noteInConflict();
      const other = await noteService.createNote('beside it');
      onPush = request => request.notes.some(note => note.id === id) ? refuse(413)() : accept(request);
      onPull = () => pullAnswer({ notes: [theirs] });
      const sent = pushes.length;

      await syncService.syncNow(true);

      expect(pushes.slice(sent).map(push => push.notes.length)).toEqual([2, 1, 1]);
      await expectStillInConflict(id);
      expect(await state(other.id)).toMatchObject({ lastSyncStatus: 'synced' });
    });

    describe('and the device disconnects and connects again', () => {
      it.each([413, 500, 507])('keeps its text when a full sync gets %i and then pulls the server\'s copy', async status => {
        const id = await noteInConflict();
        await reconnect();
        onPush = refuse(status);
        onPull = () => pullAnswer({ notes: [theirs] });

        await syncService.syncNow(true);

        await expectStillInConflict(id);
      });

      it('is sent by an ordinary first sync, and offered again', async () => {
        const id = await noteInConflict();
        await reconnect();
        onPush = reject;
        onPull = () => pullAnswer({ notes: [theirs] });
        const sent = pushes.length;

        await syncService.syncNow();

        expect(pushes.slice(sent).flatMap(push => push.notes).map(note => note.id)).toEqual([id]);
        await expectStillInConflict(id);

        await resolveKeepMine(id);
        onPush = accept;
        onPull = () => pullAnswer({}); // the same copy again would be older than what it is sent
        await syncService.syncNow();
        expect(await textOf(id)).toBe('mine');
        expect(await state(id)).toMatchObject({ lastSyncStatus: 'synced', conflictData: undefined });
      });

      it.each<[string, (id: string) => Response]>([
        ['refuses it', refuse(413)],
        ['skips it as deleted', id => pushAnswer({ skippedDeleted: [id] })],
      ])('isn\'t deleted because another device deleted it, if the server %s', async (_what, answer) => {
        const id = await noteInConflict();
        await reconnect();
        onPush = () => answer(id);
        onPull = () => pullAnswer({ deletions: [{ id, deletedAt: LATER }] });

        await syncService.syncNow();

        expect(await textOf(id)).toBe('mine');
        expect(await noteRepository.getById(id)).toMatchObject({ needsSync: true, deleted: false });
      });

      it('isn\'t deleted from the bin either', async () => {
        const id = await noteInConflict();
        await noteService.deleteNote(id);
        await reconnect();
        onPush = refuse(413);
        onPull = () => pullAnswer({ deletions: [{ id, deletedAt: LATER }] });

        await syncService.syncNow();

        expect(await textOf(id)).toBe('mine');
      });

      it('marks only the notes in a conflict, so that others give way to a deletion', async () => {
        const id = await noteInConflict();
        onPush = accept;
        const { id: settled } = await noteService.createNote('settled');
        await syncService.syncNow();

        await reconnect();

        expect((await noteRepository.getById(id))!.needsSync).toBe(true);
        expect((await noteRepository.getById(settled))!.needsSync).toBe(false);
      });
    });

    it('stays in its conflict when the device moves to another server', async () => {
      const id = await noteInConflict();
      await syncRepository.updateMetadata({ syncEndpoint: OTHER_SERVER });
      await expectStillInConflict(id);
    });

    describe('while an answer to an older push is on its way', () => {
      /** The first push is answered only once `meanwhile` has run in another tab */
      async function answeredLate(meanwhile: () => Promise<void>, sync: () => Promise<unknown>): Promise<void> {
        onPush = async request => {
          await meanwhile();
          return accept(request);
        };
        await sync();
      }

      it('keeps a conflict raised by a newer save', async () => {
        const id = await noteInConflict();
        await resolveKeepMine(id);
        await answeredLate(async () => {
          await noteService.updateNote(id, { content: 'mine, later' });
          onPush = reject;
          await anotherTab().syncNow();
          expect(await state(id)).toMatchObject({ lastSyncStatus: 'conflict' });
        }, () => syncService.syncNow());

        expect(await getConflicts()).toEqual([id]);

        onPull = () => pullAnswer({ notes: [theirs] });
        await syncService.syncNow();
        expect(await textOf(id)).toBe('mine, later');
        expect(await getConflicts()).toEqual([id]);
      });

      it('keeps a conflict raised over the same save', async () => {
        const id = await noteInConflict();
        await resolveKeepMine(id);
        await answeredLate(async () => {
          onPush = reject;
          await anotherTab().syncNow();
        }, () => syncService.syncNow());

        await expectStillInConflict(id);
      });

      it('keeps a conflict raised after the older save was read, before it was sent', async () => {
        const id = await noteInConflict();
        await resolveKeepMine(id);
        const versions = versionRepository.getVersionsForNote.bind(versionRepository);
        let other = false;
        const reads = vi.spyOn(versionRepository, 'getVersionsForNote').mockImplementation(async noteId => {
          if (!other) {
            other = true;
            await noteService.updateNote(id, { content: 'mine, later' });
            onPush = reject;
            await anotherTab().syncNow();
            onPush = accept;
          }
          return versions(noteId);
        });
        await syncService.syncNow();
        reads.mockRestore();

        expect(other).toBe(true);
        expect(await textOf(id)).toBe('mine, later');
        expect(await getConflicts()).toEqual([id]);
      });

      it('settles the conflict that the push answered, and leaves the newer save to be sent', async () => {
        const id = await noteInConflict();
        await answeredLate(
          async () => { await noteService.updateNote(id, { content: 'mine, later' }); },
          () => syncService.syncNow(true),
        );

        expect(await getConflicts()).toEqual([]);
        expect(await noteRepository.getById(id)).toMatchObject({ needsSync: true });
        expect(await textOf(id)).toBe('mine, later');
      });

      it('stays marked when the device disconnects as the refusal arrives', async () => {
        const id = await noteInConflict();
        await resolveKeepMine(id);
        onPush = reject;
        const read = noteRepository.getById.bind(noteRepository);
        let disconnected = false;
        const reads = vi.spyOn(noteRepository, 'getById').mockImplementation(async noteId => {
          // Between storing the conflict and clearing the mark
          if (!disconnected && (await syncRepository.getNoteSyncMetadata(id))?.conflictData) {
            disconnected = true;
            await syncRepository.clearAll();
          }
          return read(noteId);
        });
        await syncService.syncNow();
        reads.mockRestore();

        expect(disconnected).toBe(true);
        expect((await noteRepository.getById(id))!.needsSync).toBe(true);
      });
    });

    describe('settled while a pull is reading it', () => {
      it('isn\'t raised again by what the pull had read', async () => {
        const id = await noteInConflict();
        onPull = () => pullAnswer({ deletions: [{ id, deletedAt: LATER }] });
        await syncService.syncNow();
        expect((await state(id)).conflictData?.serverDeletedAt).toBe(LATER);

        const read = syncRepository.getNoteSyncMetadata.bind(syncRepository);
        let settled = false;
        const reads = vi.spyOn(syncRepository, 'getNoteSyncMetadata').mockImplementation(async noteId => {
          const row = await read(noteId);
          if (!settled) {
            settled = true;
            await resolveKeepMine(id);
          }
          return row;
        });
        onPull = () => pullAnswer({ notes: [theirs] });
        await syncService.syncNow();
        reads.mockRestore();

        expect(settled).toBe(true);
        expect(await textOf(id)).toBe('mine');
        expect(await getConflicts()).toEqual([]);
        expect((await state(id)).conflictData).toBeUndefined();
      });

      it('isn\'t raised again by a change to its sync state', async () => {
        const id = await noteInConflict();
        await Promise.all([resolveKeepMine(id), syncRepository.oweAttachments(id, [ID(50)])]);
        const update = syncRepository.updateNoteSyncMetadata(id, { pendingAttachmentIds: [] });
        await Promise.all([update, syncRepository.updateNoteSyncMetadata(id, { serverVersion: 7 })]);

        expect(await state(id)).toMatchObject({ pendingAttachmentIds: [], serverVersion: 7, conflictData: undefined });
      });
    });

    describe('once a conflict has settled itself', () => {
      const ways: Array<[string, (id: string) => Promise<void>]> = [
        ['the server took a later edit', async id => {
          await noteService.updateNote(id, { content: 'mine again' });
          onPush = accept;
          await syncService.syncNow();
        }],
        ['a pull brought a copy that includes this one', async id => {
          const { contentHash } = (await noteRepository.getById(id))!;
          const merged = { ...theirs, content: await encrypted('both'), contentHash: HASH('m'), parentHash: contentHash!, hashChain: [HASH('m'), contentHash!] };
          onPull = () => pullAnswer({ notes: [merged] });
          await syncService.syncNow();
          expect(await textOf(id)).toBe('both');
          onPull = () => pullAnswer({});
        }],
      ];

      it.each(ways)('because %s, doesn\'t raise it again when a push is refused', async (_why, settle) => {
        const id = await noteInConflict();
        await settle(id);
        expect(await state(id)).toMatchObject({ lastSyncStatus: 'synced', conflictData: undefined });

        await noteService.updateNote(id, { content: 'later' });
        onPush = refuse(413);
        await syncService.syncNow();

        expect((await state(id)).lastSyncStatus).toBe('error');
        expect(await getConflicts()).toEqual([]);
        expect((await noteRepository.getById(id))!.needsSync).toBe(true);
      });
    });
  });

  describe('the pull cursor', () => {
    it('starts with an empty cursor, and always sends the fields older servers require', async () => {
      serve(() => ({ nextCursor: 'c1' }));

      await syncService.syncNow();

      expect(pulls[0].cursor).toBe('');
      expect(pulls[0].knownNoteIds).toEqual([]);
      expect(pulls[0].knownAttachmentIds).toEqual([]);
      expect(pulls[0].offset).toBe(0);
    });

    it('sends the stored cursor, and stores the next one', async () => {
      await onCursor('c5');
      serve(() => ({ nextCursor: 'c6' }));

      await syncService.syncNow();

      expect(pulls[0].cursor).toBe('c5');
      expect((await metadata())?.pullCursor).toBe('c6');
    });

    it('follows hasMore with each cursor, not with an offset', async () => {
      await onCursor('c0');
      serve((_, index) => (index === 0 ? { hasMore: true, nextCursor: 'c1' } : { nextCursor: 'c2' }));

      await syncService.syncNow();

      expect(pulls.map(p => p.cursor)).toEqual(['c0', 'c1']);
      expect((await metadata())?.pullCursor).toBe('c2');
    });

    it('keeps going past a page with no notes, which can be all versions', async () => {
      await onCursor('c0');
      const note = await remoteNote(1);
      serve((_, index) => (index === 0 ? { hasMore: true, nextCursor: 'c1' } : { notes: [note], nextCursor: 'c2' }));

      await syncService.syncNow();

      expect(await noteRepository.getById(ID(1))).toBeTruthy();
    });

    it('does not save a cursor for a page it failed to apply, so the page comes again', async () => {
      await onCursor('c0');
      const original = noteRepository.createUnlessDeleted.bind(noteRepository);
      noteRepository.createUnlessDeleted = async () => { throw new Error('storage failed'); };
      const note = await remoteNote(1);
      serve(() => ({ notes: [note], nextCursor: 'c1' }));

      const result = await syncService.syncNow();
      noteRepository.createUnlessDeleted = original;

      expect(result.success).toBe(false);
      expect((await metadata())?.pullCursor).toBe('c0');
    });

    it('keeps the pages already applied when a later one fails', async () => {
      await onCursor('c0');
      serve((_, index) => {
        if (index === 0) return { hasMore: true, nextCursor: 'c1' };
        return { notes: 'not a list' as never, nextCursor: 'c2' };
      });

      const result = await syncService.syncNow();

      expect(result.success).toBe(false);
      expect((await metadata())?.pullCursor).toBe('c1');
    });

    it('stops rather than spinning if the server never moves', async () => {
      await onCursor('c0');
      serve(() => ({ hasMore: true, nextCursor: 'c0' }));

      await syncService.syncNow();

      expect(pulls).toHaveLength(1);
    });

    it('treats an unusable cursor as no cursor at all', async () => {
      await onCursor('c0');
      serve(() => ({ nextCursor: 'x'.repeat(5000) }));

      await syncService.syncNow();

      expect((await metadata())?.pullCursor).toBeUndefined();
    });

    it('accepts an empty cursor, which a server with no changes yet can send', async () => {
      serve(() => ({ nextCursor: '' }));

      await syncService.syncNow();

      expect((await metadata())?.pullCursor).toBe('');
    });

    it('stores the time the server reports, for falling back on', async () => {
      await onCursor('c0');
      serve(() => ({ nextCursor: 'c1', syncedAt: LATER }));

      await syncService.syncNow();

      expect((await metadata())?.lastSyncAt).toBe(LATER);
    });

    it('is forgotten when the account changes', async () => {
      await onCursor('c9');
      await syncRepository.updateMetadata({ userId: 'first' });
      await syncRepository.updateMetadata({ userId: 'second' });

      expect((await metadata())?.pullCursor).toBeUndefined();
    });

    it('is forgotten when the server changes', async () => {
      await onCursor('c9');
      await syncRepository.updateMetadata({ syncEndpoint: OTHER_SERVER });

      expect((await metadata())?.pullCursor).toBeUndefined();
    });
  });

  describe('moving to the cursor', () => {
    it('does one full pull the first time a server turns out to support it', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      serve((_, index) => ({ nextCursor: index === 0 ? 'c1' : 'c2' }));

      await syncService.syncNow();

      expect(pulls).toHaveLength(2);
      expect(pulls[0].lastSyncAt).toBeDefined();
      expect(pulls[1].cursor).toBe('');
      expect(pulls[1].lastSyncAt).toBeUndefined();
      expect((await metadata())?.pullCursor).toBe('c2');
    });

    it('never repeats it', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      serve(() => ({ nextCursor: 'c1' }));

      await syncService.syncNow();
      pulls = [];
      await syncService.syncNow();

      expect(pulls).toHaveLength(1);
      expect(pulls[0].cursor).toBe('c1');
    });

    it('is not needed on a device that has never synced', async () => {
      serve(() => ({ nextCursor: 'c1' }));

      await syncService.syncNow();

      expect(pulls).toHaveLength(1);
    });

    it('resumes where it left off if interrupted', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      serve((_, index) => {
        if (index === 0) return { nextCursor: 'c9' };
        if (index === 1) return { hasMore: true, nextCursor: 'c1' };
        return { notes: 'not a list' as never };
      });

      await syncService.syncNow();
      pulls = [];
      serve(() => ({ nextCursor: 'c2' }));
      await syncService.syncNow();

      expect(pulls[0].cursor).toBe('c1');
      expect(pulls).toHaveLength(1);
    });
  });

  describe('an older server', () => {
    it('pages by offset, counting notes', async () => {
      const first = await remoteNote(1);
      const second = await remoteNote(2);
      serve((_, index) => (index === 0 ? { notes: [first, second], hasMore: true } : {}));

      await syncService.syncNow();

      expect(pulls.map(p => p.offset)).toEqual([0, 2]);
    });

    it('asks for the same changes on every page', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      const note = await remoteNote(1);
      serve((_, index) => (index === 0 ? { notes: [note], hasMore: true, syncedAt: LATER } : {}));

      await syncService.syncNow();

      expect(pulls[0].lastSyncAt).toBe(pulls[1].lastSyncAt);
    });

    it('reaches back over the time a slow push can take to commit', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      serve(() => ({}));

      await syncService.syncNow();

      expect(Date.parse(pulls[0].lastSyncAt!)).toBe(Date.parse(NOW) - 2 * 60 * 1000);
    });

    it('stores when the first page began, not when the device finished', async () => {
      // Changes pushed during a long pull are stamped after the first page, and
      // would be skipped by a later time. The device clock isn't the server's at all.
      const note = await remoteNote(1);
      serve((_, index) => (index === 0
        ? { notes: [note], hasMore: true, syncedAt: NOW }
        : { syncedAt: LATER }));

      await syncService.syncNow();

      expect((await metadata())?.lastSyncAt).toBe(NOW);
    });

    it('stores nothing if the pull fails partway, so no page is skipped', async () => {
      await syncRepository.updateMetadata({ lastSyncAt: NOW });
      const note = await remoteNote(1);
      serve((_, index) => (index === 0 ? { notes: [note], hasMore: true, syncedAt: LATER } : { notes: 'bad' as never }));

      await syncService.syncNow();

      expect((await metadata())?.lastSyncAt).toBe(NOW);
    });

    it('stops rather than spinning if pages stop carrying notes', async () => {
      serve(() => ({ hasMore: true }));

      await syncService.syncNow();

      expect(pulls).toHaveLength(1);
    });

    it('falls back cleanly when a server loses the cursor', async () => {
      await onCursor('c5');
      serve(() => ({}));

      await syncService.syncNow();

      expect((await metadata())?.pullCursor).toBeUndefined();
      expect(pulls[0].lastSyncAt).toBeDefined();
    });
  });

  describe('attachmentsAuthoritative', () => {
    async function dirtyNote(n: number, overrides: Partial<Note> = {}): Promise<void> {
      await noteRepository.create(createTestNote({
      tags: [],
        id: ID(n), content: await encrypted('x'), needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')], ...overrides,
      }));
    }

    it('is sent on every batch, so a removal reaches the server', async () => {
      for (let n = 1; n <= 101; n++) await dirtyNote(n);
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes.length).toBeGreaterThan(1);
      expect(pushes.every(p => p.attachmentsAuthoritative === true)).toBe(true);
    });

    it('is left off for a push holding a note with no hash, which can be accepted on timestamps alone', async () => {
      // Its list can be stale, and the flag would then remove what another device added
      await dirtyNote(1);
      await dirtyNote(2, { contentHash: undefined, hashChain: undefined });
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes[0].attachmentsAuthoritative).toBeUndefined();
    });

    it('is not sent on a repair push, which carries no notes', async () => {
      await dirtyNote(1, { attachments: [{ id: ID(90), filename: 'f', mimeType: 'image/png', size: 3, data: ID(90) }] });
      serve(() => ({}), body => (body.notes.length > 0
        ? { accepted: [{ id: ID(1) }], attachmentWarnings: [{ noteId: ID(1), attachmentIds: [ID(90)] }] }
        : {}));
      const { attachmentRepository } = await import('./attachmentRepository');
      await attachmentRepository.storeBlob(ID(90), new Uint8Array([1, 2, 3]).buffer);

      await syncService.syncNow();

      expect(pushes).toHaveLength(2);
      expect(pushes[1].notes).toEqual([]);
      expect(pushes[1].attachmentsAuthoritative).toBeUndefined();
    });
  });

  describe('deletions', () => {
    const pending = () => noteRepository.getPendingDeletions();

    async function deleteHere(n: number): Promise<void> {
      await noteRepository.create(createTestNote({ tags: [], id: ID(n), content: await encrypted('x'), needsSync: false }));
      await noteRepository.permanentDelete(ID(n));
    }

    it('stops sending one the server refused, and the note comes back through the pull', async () => {
      await deleteHere(1);
      const note = await remoteNote(1);
      serve(() => ({ notes: [note] }), () => ({ rejectedDeletions: [ID(1)] }));

      await syncService.syncNow();
      expect(await noteRepository.getById(ID(1))).toBeTruthy();
      expect(await pending()).toEqual([]);

      pushes = [];
      await syncService.syncNow();
      expect(pushes).toEqual([]);
    });

    it('marks the rest as synced', async () => {
      await deleteHere(1);
      await deleteHere(2);
      serve(() => ({}), () => ({ rejectedDeletions: [ID(1)] }));

      await syncService.syncNow();

      expect(await pending()).toEqual([]);
      const { getDB, STORES } = await import('./db');
      const rows = await getDB().getAll(STORES.DELETIONS);
      expect(rows.map(row => row.id)).toEqual([ID(2)]);
    });

    it('treats a server that sends no list as refusing nothing', async () => {
      await deleteHere(1);
      serve(() => ({}));

      await syncService.syncNow();

      expect(await pending()).toEqual([]);
    });

    it('sends a deletion when no note has changed', async () => {
      await deleteHere(1);
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes).toHaveLength(1);
      expect(pushes[0].notes).toEqual([]);
      expect(pushes[0].deletions?.map(d => d.id)).toEqual([ID(1)]);
    });

    it('ignores an id it never sent', async () => {
      await deleteHere(1);
      serve(() => ({}), () => ({ rejectedDeletions: [ID(99), 'not an id' as never] }));

      await syncService.syncNow();

      const { getDB, STORES } = await import('./db');
      expect((await getDB().getAll(STORES.DELETIONS)).map(row => row.id)).toEqual([ID(1)]);
    });
  });

  describe('a copy of a note that this device can\'t read', () => {
    const UNREADABLE = '{"ciphertext":"AAAA","iv":"AAAAAAAAAAAAAAAA"}';
    const textOf = async (id: string) => (await noteService.getNote(id))?.content;
    const refused = () => get(rejectedRemoteRecords).map(({ kind, id, reason }) => [kind, id, reason]);
    beforeEach(resetVaultHealth);
    afterEach(resetVaultHealth);

    /** A note with a tag, as both have it */
    async function inStep(): Promise<string> {
      serve(() => ({ notes: [], nextCursor: 'c0' }), request => ({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW })) }) as PushResponse);
      const { id } = await noteService.createNote('the good text', ['tag']);
      await syncService.syncNow();
      expect((await noteRepository.getById(id))!.needsSync).toBe(false);
      return id;
    }
    const copyOf = (id: string, over: Record<string, unknown>) => remoteNote(1, { id, ...over });

    it.each([
      ['text', { content: UNREADABLE }],
      ['text, and in the bin', { content: UNREADABLE, deleted: true, deletedAt: LATER }],
      ['tags', { tags: [UNREADABLE] }],
    ])('doesn\'t replace the good one, and is told of: its %s', async (_what, over) => {
      const id = await inStep();
      const bad = await copyOf(id, over);
      serve(() => ({ notes: [bad], nextCursor: 'c1' }));
      for (const isFull of [false, true]) {
        expect(await syncService.syncNow(isFull)).toMatchObject({ success: true });
        expect(await noteService.getNote(id)).toMatchObject({ content: 'the good text', tags: ['tag'], deleted: false });
        expect(refused()).toEqual([['note', id, 'unreadable']]);
        expect(get(outOfStep)).toBe(1);
      }

      // One that can be read again is taken, and there is nothing to tell any more
      const good = await copyOf(id, { content: await encrypted('a later text'), tags: [await encrypted('"new"')], contentHash: HASH('d'), hashChain: [HASH('d'), HASH('b')], parentHash: HASH('b') });
      serve(() => ({ notes: [good], nextCursor: 'c2' }));
      await syncService.syncNow();
      expect(await noteService.getNote(id)).toMatchObject({ content: 'a later text', tags: ['new'] });
      expect(refused()).toEqual([]);
      expect(get(outOfStep)).toBe(0);
    });

    it('is no longer told of once the server has the one that this device kept', async () => {
      const id = await inStep();
      const { contentHash, hashChain, parentHash } = (await noteRepository.getById(id))!;
      const copies = [await copyOf(id, { content: UNREADABLE }), await copyOf(id, { content: await encrypted('the good text'), tags: [await encrypted('"tag"')], contentHash, hashChain, parentHash })];
      for (const [index, copy] of copies.entries()) {
        serve(() => ({ notes: [copy], nextCursor: `c${index + 1}` }));
        await syncService.syncNow();
        expect(refused()).toHaveLength(1 - index);
      }
      expect(await textOf(id)).toBe('the good text');
    });

    it('is no longer told of once the server has this device\'s, or the note is gone', async () => {
      const ids = [await inStep(), await inStep(), await inStep()];
      const bad = await Promise.all(ids.map(id => copyOf(id, { content: UNREADABLE })));
      serve(() => ({ notes: bad, nextCursor: 'c1' }));
      await syncService.syncNow();
      expect(refused()).toHaveLength(3);

      await noteService.updateNote(ids[0], { content: 'written since' });
      await noteService.permanentlyDeleteNote(ids[1]);
      serve(() => ({ nextCursor: 'c2', deletions: [{ id: ids[2], deletedAt: LATER }] }), request => ({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW })) }) as PushResponse);
      await syncService.syncNow();
      expect(await textOf(ids[0])).toBe('written since');
      expect(refused()).toEqual([]);
    });

    it('is taken if the one here can\'t be read either', async () => {
      const id = await inStep();
      await noteRepository.amend(id, note => { note.content = UNREADABLE; });
      const bad = await copyOf(id, { content: '{"ciphertext":"BBBB","iv":"AAAAAAAAAAAAAAAA"}' });
      serve(() => ({ notes: [bad], nextCursor: 'c1' }));
      await syncService.syncNow();
      expect((await noteRepository.getById(id))!.content).toBe(bad.content);
      expect(refused()).toEqual([]);
    });
  });

  describe('saved searches', () => {
    it('are sent when no note has changed', async () => {
      const { create } = await import('./savedSearchRepository');
      await create('a', 'b');
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes).toHaveLength(1);
      expect(pushes[0].savedSearches).toHaveLength(1);
    });
  });

  describe('nothing to push', () => {
    it('sends nothing at all', async () => {
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes).toEqual([]);
    });
  });

  describe('locks', () => {
    it('are pushed, so a push here cannot clear one set elsewhere', async () => {
      await noteRepository.create(createTestNote({
      tags: [],
        id: ID(1), content: await encrypted('x'), needsSync: true,
        locked: true, lockedAt: NOW, contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')],
      }));
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes[0].notes[0].locked).toBe(true);
      expect(pushes[0].notes[0].lockedAt).toBe(NOW);
    });
  });

  // These move megabytes through real base64, which takes a while on a busy machine
  describe('pushes the server refuses', { timeout: 30_000 }, () => {
    const MB = 1024 * 1024;

    // What it remembers of refused blobs outlives a test, and the ids are used again
    beforeEach(() => {
      const memory = syncService as unknown as { refusedBlobs?: Map<string, number>; refusedNotice?: { at: number; ids: string } };
      memory.refusedBlobs?.clear();
      memory.refusedNotice = { at: 0, ids: '' };
    });

    async function noteWithBlob(n: number, bytes: number, overrides: Partial<Note> = {}): Promise<void> {
      const { attachmentRepository } = await import('./attachmentRepository');
      await attachmentRepository.storeBlob(ID(100 + n), new Uint8Array(bytes).buffer);
      await noteRepository.create(createTestNote({
      tags: [],
        id: ID(n), content: await encrypted('x'), needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')],
        attachments: [{ id: ID(100 + n), filename: 'f', mimeType: 'image/png', size: bytes, data: ID(100 + n) }],
        ...overrides,
      }));
    }

    const accept = (body: SyncPushRequest) => ({ accepted: body.notes.map(n => ({ id: n.id })) });
    const payloadBytes = (body: SyncPushRequest) => body.attachments.reduce((sum, a) => sum + a.data.length, 0);

    /**
     * The server's rule: over the limit fails the whole push, and writes nothing.
     * The push numbered `failAt` fails with `failStatus`, whatever it holds.
     */
    function serveWithLimit(limit: number, failAt?: number, failStatus = 500) {
      server.use(
        http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })),
        http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
          const body = await request.json() as SyncPushRequest;
          pushes.push(body);
          if (pushes.length === failAt) return new HttpResponse('nope', { status: failStatus });
          if (payloadBytes(body) > limit) return new HttpResponse('too large', { status: 413 });
          return HttpResponse.json({ rejected: [], ...accept(body) });
        }),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, async ({ request }) => {
          pulls.push(await request.json() as SyncPullRequest);
          return HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW });
        }),
      );
    }

    it('sizes batches by bytes, not just by note count', async () => {
      await noteWithBlob(1, 2 * MB);
      await noteWithBlob(2, 2 * MB);
      await noteWithBlob(3, 2 * MB);
      serve(() => ({}), accept);

      await syncService.syncNow();

      expect(pushes.length).toBeGreaterThanOrEqual(2);
      for (const body of pushes) {
        expect(payloadBytes(body)).toBeLessThanOrEqual(5 * MB);
      }
      expect(pushes.flatMap(p => p.notes.map(n => n.id)).sort()).toEqual([ID(1), ID(2), ID(3)]);
    });

    it('still pulls when a push fails', async () => {
      await noteWithBlob(1, 16);
      server.use(
        http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })),
        http.post(`${ENDPOINT}/api/v1/sync/push`, () => new HttpResponse('nope', { status: 500 })),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, async ({ request }) => {
          pulls.push(await request.json() as SyncPullRequest);
          return HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW });
        }),
      );

      const result = await syncService.syncNow();

      expect(pulls).toHaveLength(1);
      expect(result.success).toBe(false);
    });

    it('splits a batch the account limit refuses, so the rest get through', async () => {
      await noteWithBlob(1, 600 * 1024);
      await noteWithBlob(2, 600 * 1024);
      await noteWithBlob(3, 600 * 1024);
      serveWithLimit(MB);

      await syncService.syncNow();

      for (const n of [1, 2, 3]) {
        expect((await noteRepository.getById(ID(n)))?.needsSync).toBe(false);
      }
    });

    it('isolates the one blob that can never fit, and syncs its note and the others', async () => {
      await noteWithBlob(1, 16);
      await noteWithBlob(2, 2 * MB);
      await noteWithBlob(3, 16);
      serveWithLimit(MB);

      const result = await syncService.syncNow();

      expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(false);
      expect((await noteRepository.getById(ID(3)))?.needsSync).toBe(false);
      expect((await noteRepository.getById(ID(2)))?.needsSync).toBe(false);
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([ID(102)]);
      expect(pulls).toHaveLength(1);
      expect(result.success).toBe(true);
    });

    it('sends a blob once, not with every later edit of its note', async () => {
      await noteWithBlob(1, 16);
      serve(() => ({}), accept);
      await syncService.syncNow();
      expect(pushes[0].attachments).toHaveLength(1);

      pushes = [];
      const note = await noteRepository.getById(ID(1)) as Note;
      await noteRepository.update({ ...note, needsSync: true }, false, true);
      await syncService.syncNow();

      expect(pushes[0].attachments).toEqual([]);
    });

    it('does not send a blob back to the server it came from', async () => {
      const attachment = { id: ID(190), filename: 'f', mimeType: 'image/png', size: 3, data: ID(190) };
      const note = await remoteNote(1, { attachments: [attachment] });
      serve(() => ({ notes: [note], attachments: [{ id: ID(190), data: 'AQID' }] }), accept);
      await syncService.syncNow();

      const stored = await noteRepository.getById(ID(1)) as Note;
      await noteRepository.update({ ...stored, needsSync: true }, false, true);
      await syncService.syncNow();

      expect(pushes[0].notes).toHaveLength(1);
      expect(pushes[0].attachments).toEqual([]);
    });

    it('sends a blob again if the push it went with was not accepted', async () => {
      await noteWithBlob(1, 16);
      serve(() => ({}), () => ({ accepted: [] }));
      await syncService.syncNow();

      pushes = [];
      await syncService.syncNow();

      expect(pushes[0].attachments).toHaveLength(1);
    });

    it('re-uploads a blob the server says it lost, even after sending it once', async () => {
      await noteWithBlob(1, 16);
      serve(() => ({}), accept);
      await syncService.syncNow();

      pushes = [];
      const note = await noteRepository.getById(ID(1)) as Note;
      await noteRepository.update({ ...note, needsSync: true }, false, true);
      serve(() => ({}), body => (body.notes.length > 0
        ? { ...accept(body), attachmentWarnings: [{ noteId: ID(1), attachmentIds: [ID(101)] }] }
        : {}));
      await syncService.syncNow();

      expect(pushes[1].attachments.map(a => a.id)).toEqual([ID(101)]);
    });

    it('re-uploads lost blobs in pieces the server can take', async () => {
      await noteWithBlob(1, 3 * MB);
      await noteWithBlob(2, 3 * MB);
      serve(() => ({}), accept);
      await syncService.syncNow();

      pushes = [];
      for (const n of [1, 2]) {
        const note = await noteRepository.getById(ID(n)) as Note;
        await noteRepository.update({ ...note, needsSync: true }, false, true);
      }
      serve(() => ({}), body => (body.notes.length > 0
        ? { ...accept(body), attachmentWarnings: [
            { noteId: ID(1), attachmentIds: [ID(101)] }, { noteId: ID(2), attachmentIds: [ID(102)] },
          ] }
        : {}));
      await syncService.syncNow();

      const repairs = pushes.filter(p => p.notes.length === 0);
      expect(repairs).toHaveLength(2);
    });

    const BLOB = 1.6 * MB; // about 2.1 MB in a push, so two never fit together
    async function noteWithBlobs(n: number, sizes: number[]): Promise<string[]> {
      const { attachmentRepository } = await import('./attachmentRepository');
      const ids = sizes.map((_, i) => ID(200 + 10 * n + i));
      for (const [i, id] of ids.entries()) await attachmentRepository.storeBlob(id, new Uint8Array(sizes[i]).buffer);
      const filename = await encrypted('plan.png');
      await noteWithBlob(n, 16, { attachments: ids.map((id, i) => ({ id, filename, mimeType: 'image/png', size: sizes[i], data: id })) });
      return ids;
    }

    const sentIds = () => pushes.flatMap(p => p.attachments.map(a => a.id));

    /** A note the server has, with every blob but the first still owed */
    async function noteWithOwedBlobs(sizes: number[]): Promise<{ sent: string; owed: string[] }> {
      const [sent, ...owed] = await noteWithBlobs(1, sizes);
      serveWithLimit(5 * MB, 2);
      await syncService.syncNow();
      expect(await syncRepository.getOwedAttachmentIds()).toEqual(owed);
      pushes = [];
      serveWithLimit(5 * MB);
      return { sent, owed };
    }

    it('sends a note whose blobs exceed the limit together, in pushes that each fit', async () => {
      const ids = await noteWithBlobs(1, [BLOB, BLOB, BLOB]);
      serveWithLimit(5 * MB);
      await syncService.syncNow();
      expect(pushes.map(p => p.notes.length)).toEqual([1, 0, 0]);
      expect(pushes[0].notes[0].attachments.map(a => a.id)).toEqual(ids);
      expect(pushes.map(p => p.attachmentsAuthoritative)).toEqual([true, undefined, undefined]);
      expect(pushes.flatMap(p => p.attachments.map(a => a.id)).sort()).toEqual(ids);
      expect(pushes.every(p => payloadBytes(p) <= 5 * MB)).toBe(true);
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
    });

    it('carries on with the blobs still to go after a failure part-way', async () => {
      const ids = await noteWithBlobs(1, [BLOB, BLOB, BLOB]);
      serveWithLimit(5 * MB, 2);
      await syncService.syncNow();
      const sent = pushes[0].attachments.map(a => a.id);
      pushes = [];
      serveWithLimit(5 * MB);
      await syncService.syncNow();
      expect(pushes.flatMap(p => p.notes)).toEqual([]);
      expect(pushes.flatMap(p => p.attachments.map(a => a.id)).sort()).toEqual(ids.filter(id => !sent.includes(id)));
    });

    it('halves blob pushes for an account with a lower limit', async () => {
      const ids = await noteWithBlobs(1, [600 * 1024, 600 * 1024, 600 * 1024]);
      serveWithLimit(MB);
      await syncService.syncNow();
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
      expect(pushes.filter(p => payloadBytes(p) <= MB).flatMap(p => p.attachments.map(a => a.id)).sort()).toEqual(ids);
      expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.uploadedAttachmentIds?.sort()).toEqual(ids);
    });

    it('does not send a deferred blob twice when the server warns about it', async () => {
      const ids = await noteWithBlobs(1, [BLOB, BLOB]);
      serve(() => ({}), b => b.notes.length ? { ...accept(b), attachmentWarnings: [{ noteId: ID(1), attachmentIds: [ids[1]] }] } : {});
      await syncService.syncNow();
      expect(pushes.flatMap(p => p.attachments.map(a => a.id))).toEqual(ids);
    });

    it('forgets an owed blob that has gone from this device', async () => {
      const { attachmentRepository } = await import('./attachmentRepository');
      const { owed } = await noteWithOwedBlobs([BLOB, BLOB, BLOB]);
      await attachmentRepository.deleteBlob(owed[0]);

      const result = await syncService.syncNow();

      expect(result.success).toBe(true);
      expect(sentIds()).toEqual([owed[1]]);
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
    });

    it('does not send an owed blob whose attachment was removed from the note', async () => {
      const { sent, owed } = await noteWithOwedBlobs([BLOB, BLOB, BLOB]);
      const note = await noteRepository.getById(ID(1)) as Note;
      const attachments = note.attachments.filter(a => a.id !== owed[0]);
      await noteRepository.update({ ...note, attachments, needsSync: true }, false, true);

      await syncService.syncNow();

      expect(pushes[0].notes[0].attachments.map(a => a.id)).toEqual([sent, owed[1]]);
      expect(sentIds()).toEqual([owed[1]]);
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
    });

    it('does not send an owed blob whose attachment a pull took off the note', async () => {
      const { sent } = await noteWithOwedBlobs([BLOB, BLOB]);
      const note = await noteRepository.getById(ID(1)) as Note;
      await noteRepository.update({ ...note, attachments: note.attachments.filter(a => a.id === sent) }, false, true);

      await syncService.syncNow();

      expect(pushes).toEqual([]);
    });

    describe('an owed blob only a version still lists', () => {
      /** The note drops its owed blob, as replacing a drawing does, with the state before in its history */
      async function dropOwedBlob(overrides: Partial<Note> = {}): Promise<{ sent: string; owed: string; note: Note }> {
        const { versionRepository } = await import('./versionRepository');
        const { sent, owed: [owed] } = await noteWithOwedBlobs([BLOB, BLOB]);
        const before = await noteRepository.getById(ID(1)) as Note;
        const { noteVersion } = await versionRepository.snapshot(before, { syncedAt: NOW, reason: 'manual-sync' });
        const attachments = before.attachments.filter(a => a.id !== owed);
        const note = { ...before, version: noteVersion, attachments, needsSync: true, ...overrides };
        await noteRepository.update(note, false, true);
        return { sent, owed, note };
      }

      it('sends an owed blob that only a version of the note still lists', async () => {
        const { sent, owed } = await dropOwedBlob();

        await syncService.syncNow();

        expect(pushes.map(p => p.notes.length)).toEqual([1, 0]);
        expect(pushes[0].notes[0].attachments.map(a => a.id)).toEqual([sent]);
        expect(pushes.map(p => p.attachments.map(a => a.id))).toEqual([[], [owed]]);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
      });

      it('keeps a blob owed when the push that drops it is accepted, if a version lists it', async () => {
        const { sent, owed } = await dropOwedBlob();
        serveWithLimit(5 * MB, 2);

        await syncService.syncNow();

        expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(false);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([owed]);
        expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.uploadedAttachmentIds).toEqual([sent]);
      });

      it('a binned note\'s version-held blob waits until the note is restored', async () => {
        const { owed, note } = await dropOwedBlob({ deleted: true, deletedAt: NOW });

        await syncService.syncNow();
        expect(pushes.map(p => p.notes.length)).toEqual([1]);
        expect(sentIds()).toEqual([]);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([owed]);

        await noteRepository.update({ ...note, deleted: false, deletedAt: undefined, needsSync: false }, false, true);
        await syncService.syncNow();
        expect(sentIds()).toEqual([owed]);
      });

      it('does not name a refused blob that only history holds', async () => {
        const error = vi.spyOn(toast, 'error');
        error.mockClear();
        const { owed } = await dropOwedBlob();
        serveWithLimit(MB);

        await syncService.syncNow();
        expect(sentIds()).toEqual([owed]);
        expect(error).not.toHaveBeenCalled();
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([owed]);

        // Held back like any refused blob, until a full sync
        pushes = [];
        await syncService.syncNow();
        expect(pushes).toEqual([]);

        serveWithLimit(5 * MB);
        await syncService.syncNow(true);
        expect(sentIds()).toContain(owed);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
        expect(error).not.toHaveBeenCalled();
      });

      it('names only the refused blob a note still lists when history holds another', async () => {
        const error = vi.spyOn(toast, 'error');
        error.mockClear();
        const { owed } = await dropOwedBlob();
        const live = { id: ID(102), filename: await encrypted('live.png'), mimeType: 'image/png', size: 2 * MB, data: ID(102) };
        await noteWithBlob(2, 2 * MB, { attachments: [live] });
        serveWithLimit(MB);

        await syncService.syncNow();

        expect(error.mock.calls).toEqual([['sync.attachmentsRefused: live.png']]);
        expect((await syncRepository.getOwedAttachmentIds()).sort()).toEqual([ID(102), owed].sort());
      });
    });

    it('does not send an owed blob while its note is in the bin, and does once it is restored', async () => {
      const { owed } = await noteWithOwedBlobs([BLOB, BLOB]);
      const note = await noteRepository.getById(ID(1)) as Note;
      await noteRepository.update({ ...note, deleted: true, deletedAt: NOW }, false, true);

      await syncService.syncNow();
      expect(pushes).toEqual([]);

      await noteRepository.update({ ...note, deleted: false, deletedAt: undefined }, false, true);
      await syncService.syncNow();
      expect(sentIds()).toEqual(owed);
    });

    it('does not send an owed blob whose note was permanently deleted', async () => {
      const { noteService } = await import('./noteService');
      await noteWithOwedBlobs([BLOB, BLOB]);
      await noteService.permanentlyDeleteNote(ID(1));

      await syncService.syncNow();

      expect(pushes).toHaveLength(1);
      expect(pushes[0].deletions?.map(d => d.id)).toEqual([ID(1)]);
      expect(sentIds()).toEqual([]);
    });

    it('names an attachment too large on its own, and syncs the rest', async () => {
      const error = vi.spyOn(toast, 'error');
      const [big, small] = await noteWithBlobs(1, [2 * MB, 16]);
      await noteWithBlob(2, 16);
      serveWithLimit(MB);
      const result = await syncService.syncNow();
      expect(error).toHaveBeenCalledWith('sync.attachmentsRefused: plan.png');
      expect(error).not.toHaveBeenCalledWith('sync.notesRefused');
      expect(await syncRepository.getOwedAttachmentIds()).toEqual([big]);
      expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.uploadedAttachmentIds).toContain(small);
      expect((await noteRepository.getById(ID(2)))?.needsSync).toBe(false);
      expect(pulls).toHaveLength(1);
      expect(result.success).toBe(true);
    });

    describe('a blob refused on its own', () => {
      const MINUTE = 60 * 1000;
      const REFUSED = 'sync.attachmentsRefused: plan.png';
      let now: number;
      let error: { mock: { calls: unknown[][] } };

      const notices = () => error.mock.calls.map(([message]) => message);

      beforeEach(() => {
        now = Date.parse(NOW);
        vi.spyOn(Date, 'now').mockImplementation(() => now);
        error = vi.spyOn(toast, 'error');
        serveWithLimit(MB);
      });

      async function syncAfter(minutes: number, full = false): Promise<void> {
        now += minutes * MINUTE;
        pushes = [];
        await syncService.syncNow(full);
      }

      it('is not sent or mentioned again for an hour, and then is', async () => {
        const ids = await noteWithBlobs(1, [2 * MB]);
        await syncAfter(0);
        expect(notices()).toEqual([REFUSED]);

        await syncAfter(59);
        expect(pushes).toEqual([]);
        expect(notices()).toEqual([REFUSED]);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual(ids);

        await syncAfter(1);
        expect(sentIds()).toEqual(ids);
        expect(notices()).toEqual([REFUSED, REFUSED]);
      });

      it('is mentioned again at once after disconnecting', async () => {
        await noteWithBlobs(1, [2 * MB]);
        const connection = await syncRepository.getMetadata();
        await syncAfter(0);

        server.use(http.delete(`${ENDPOINT}/api/v1/sync/device`, () => new HttpResponse(null, { status: 204 })));
        await syncService.disconnect();
        await syncRepository.updateMetadata(connection!);
        const note = await noteRepository.getById(ID(1)) as Note;
        await noteRepository.update({ ...note, needsSync: true }, false, true);
        await syncAfter(5);

        expect(notices()).toEqual([REFUSED, REFUSED]);
      });

      it('does not go with an edit of its note in that hour, and is still owed', async () => {
        const ids = await noteWithBlobs(1, [2 * MB]);
        await syncAfter(0);
        const note = await noteRepository.getById(ID(1)) as Note;
        await noteRepository.update({ ...note, needsSync: true }, false, true);

        await syncAfter(5);

        expect(pushes.map(p => p.notes.length)).toEqual([1]);
        expect(sentIds()).toEqual([]);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual(ids);
      });

      it('is mentioned sooner if another is refused too, but no more often for that', async () => {
        await noteWithBlobs(1, [2 * MB]);
        await syncAfter(0);
        await noteWithBlobs(2, [2 * MB]);

        await syncAfter(30);
        expect(notices()).toEqual([REFUSED, `${REFUSED}, plan.png`]);

        await syncAfter(30);
        expect(sentIds()).toEqual([ID(210)]);
        expect(notices()).toHaveLength(2);
      });

      it('is tried again by a full sync, which only the user starts', async () => {
        const ids = await noteWithBlobs(1, [2 * MB]);
        await syncAfter(0);
        serveWithLimit(5 * MB);

        await syncAfter(5, true);

        expect(sentIds()).toEqual(ids);
        expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
      });

      it('is named and held back even if a later blob fails for another reason', async () => {
        const [, small] = await noteWithBlobs(1, [2 * MB, 16]);
        serveWithLimit(MB, 5); // the note with both, the note alone, both, the big one, the small one

        const result = await syncService.syncNow();
        expect(result.success).toBe(false);
        expect(pushes[4].attachments.map(a => a.id)).toEqual([small]);
        expect(notices()).toEqual([REFUSED]);

        serveWithLimit(MB);
        await syncAfter(5);
        expect(sentIds()).toEqual([small]);
      });
    });

    it('does not repeat a refused push that carried no blobs', async () => {
      await noteWithBlobs(1, [3.5 * MB]); // over a push's own size, so the note goes first without it
      server.use(
        http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })),
        http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
          pushes.push(await request.json() as SyncPushRequest);
          return new HttpResponse('too large', { status: 413 });
        }),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, () => HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW })),
      );

      await syncService.syncNow();

      expect(pushes.map(p => p.attachments.length)).toEqual([0]);
      expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.lastSyncStatus).toBe('error');
    });

    it('keeps the blobs still to go if the account fills up part-way', async () => {
      const quota = syncService as unknown as { quotaNoticeAt: number };
      quota.quotaNoticeAt = 0;
      const error = vi.spyOn(toast, 'error');
      const ids = await noteWithBlobs(1, [BLOB, BLOB, BLOB, BLOB]);
      serveWithLimit(5 * MB, 3, 507);

      const result = await syncService.syncNow();
      quota.quotaNoticeAt = 0;

      expect(result.success).toBe(false);
      expect(error.mock.calls).toEqual([['sync.storageQuotaExceeded']]);
      expect(await syncRepository.getOwedAttachmentIds()).toEqual(ids.slice(2));
      expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(false);
      expect(pulls).toHaveLength(1);
    });
  });

  describe('being refused by the server', () => {
    function refuseEverything(status: number, headers: Record<string, string> = {}) {
      server.use(
        http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, () => new HttpResponse('refused', { status, headers })),
      );
    }

    afterEach(() => {
      (syncService as unknown as { retryNotBefore: number }).retryNotBefore = 0;
      syncService.cancelPendingBackgroundSync();
    });

    it('keeps the credentials on a 403, says why, and stops background sync', async () => {
      const error = vi.spyOn(toast, 'error');
      const stop = vi.spyOn(syncService, 'disableAutoSync');
      refuseEverything(403);
      const before = await metadata();

      await syncService.syncNow();

      expect((await metadata())?.apiKey).toBe(before?.apiKey);
      expect((await metadata())?.syncEnabled).toBe(true);
      expect(stop).toHaveBeenCalled();
      expect(error).toHaveBeenCalledWith('sync.accountDisabled');
    });

    it('waits as long as a 429 asks before trying again', async () => {
      refuseEverything(429, { 'Retry-After': '30' });
      await syncService.syncNow();

      expect((await syncService.syncNow()).error).toBe('Rate limited');

      vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 31_000);
      expect((await syncService.syncNow()).error).not.toBe('Rate limited');
    });

    it('does not let a server stop it syncing for a year', async () => {
      refuseEverything(429, { 'Retry-After': String(365 * 24 * 3600) });
      await syncService.syncNow();

      vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 3601_000);
      expect((await syncService.syncNow()).error).not.toBe('Rate limited');
    });
  });

  describe('a busy, slow or full server', () => {
    afterEach(() => {
      (syncService as unknown as { retryNotBefore: number }).retryNotBefore = 0;
      (syncService as unknown as { quotaNoticeAt: number }).quotaNoticeAt = 0;
      syncService.cancelPendingBackgroundSync();
    });

    async function dirtyNote(n: number): Promise<void> {
      await noteRepository.create(createTestNote({
      tags: [],
        id: ID(n), content: await encrypted('x'), needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')],
      }));
    }

    /** `push` decides the status of each push: 200 accepts its notes */
    function serveStatuses(push: (body: SyncPushRequest) => number, headers: Record<string, string> = {}) {
      server.use(
        http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })),
        http.post(`${ENDPOINT}/api/v1/sync/push`, async ({ request }) => {
          const body = await request.json() as SyncPushRequest;
          pushes.push(body);
          const status = push(body);
          return status === 200
            ? HttpResponse.json({ accepted: body.notes.map(n => ({ id: n.id })), rejected: [] })
            : new HttpResponse('{"error":"no"}', { status, headers });
        }),
        http.post(`${ENDPOINT}/api/v1/sync/pull`, async ({ request }) => {
          pulls.push(await request.json() as SyncPullRequest);
          return HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW });
        }),
      );
    }

    describe('408', () => {
      it('tries a batch again in smaller pieces, which are likelier to finish', async () => {
        await dirtyNote(1);
        await dirtyNote(2);
        serveStatuses(body => (body.notes.length > 1 ? 408 : 200));

        const result = await syncService.syncNow();

        expect(result.success).toBe(true);
        expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(false);
        expect((await noteRepository.getById(ID(2)))?.needsSync).toBe(false);
      });

      it('leaves a single note marked, without treating it as refused', async () => {
        await dirtyNote(1);
        serveStatuses(() => 408);

        const result = await syncService.syncNow();

        expect(result.success).toBe(false);
        expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(true);
        expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.lastSyncStatus).not.toBe('error');
        expect(pulls).toHaveLength(1);
      });
    });

    describe('503', () => {
      it('waits as long as it is told, then tries again by itself', async () => {
        // With live updates on, periodic sync is suspended, so nothing else would
        await dirtyNote(1);
        const schedule = vi.spyOn(window, 'setTimeout');
        serveStatuses(() => 503, { 'Retry-After': '30' });

        await syncService.syncNow();
        expect((await syncService.syncNow()).error).toBe('Rate limited');

        // Not the 30,000 of a request timeout: the wait, plus a small margin
        const retry = schedule.mock.calls.find(([, delay]) => (delay ?? 0) > 30_000 && (delay ?? 0) < 31_000);
        expect(retry).toBeDefined();

        vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 31_000);
        serveStatuses(() => 200);
        (retry?.[0] as () => void)();

        await vi.waitFor(async () => expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(false));
      });

      it('does not split a batch, which would only add to the load', async () => {
        await dirtyNote(1);
        await dirtyNote(2);
        serveStatuses(() => 503, { 'Retry-After': '30' });

        await syncService.syncNow();

        expect(pushes).toHaveLength(1);
      });
    });

    describe('507', () => {
      const quotaNotices = (spy: { mock: { calls: unknown[][] } }) =>
        spy.mock.calls.filter(([message]) => message === 'sync.storageQuotaExceeded');

      it('tells the user, keeps the note marked, and still pulls', async () => {
        const error = vi.spyOn(toast, 'error');
        await dirtyNote(1);
        serveStatuses(() => 507);

        const result = await syncService.syncNow();

        expect(result.success).toBe(false);
        expect(quotaNotices(error)).toHaveLength(1);
        expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(true);
        expect(pulls).toHaveLength(1);
      });

      it('does not repeat itself on every background sync', async () => {
        const error = vi.spyOn(toast, 'error');
        await dirtyNote(1);
        serveStatuses(() => 507);

        await syncService.syncNow();
        await syncService.syncNow();

        expect(quotaNotices(error)).toHaveLength(1);
      });

      it('does not split a batch, because no piece would fit', async () => {
        await dirtyNote(1);
        await dirtyNote(2);
        serveStatuses(() => 507);

        await syncService.syncNow();

        expect(pushes).toHaveLength(1);
      });

      it('still sends deletions, so the user can make room', async () => {
        await noteRepository.create(createTestNote({ tags: [], id: ID(1), content: await encrypted('x'), needsSync: false }));
        await noteRepository.permanentDelete(ID(1));
        const { create } = await import('./savedSearchRepository');
        await create('a', 'b');
        serveStatuses(body => (body.savedSearches ? 507 : 200));

        await syncService.syncNow();

        expect(await noteRepository.getPendingDeletions()).toEqual([]);
      });
    });
  });

  describe('a long sync', () => {
    it('is not mistaken for a stuck one while pages keep arriving', async () => {
      // Two minutes with nothing happening means stuck. A big vault passes that
      // while working normally, and a second sync would start alongside it.
      await onCursor('c0');
      let now = Date.now();
      vi.spyOn(Date, 'now').mockImplementation(() => now);
      let overlapping: { success: boolean; error?: string } | undefined;

      server.use(http.get(`${ENDPOINT}/api/v1/sync/status`, () => HttpResponse.json({ serverTime: NOW })));
      serve((_, index) => {
        now += 90_000;
        return index < 2 ? { hasMore: true, nextCursor: `c${index + 1}` } : { nextCursor: 'done' };
      });
      const original = syncRepository.updateMetadata.bind(syncRepository);
      vi.spyOn(syncRepository, 'updateMetadata').mockImplementation(async update => {
        if (update.pullCursor === 'c2') {
          overlapping = await syncService.syncNow();
        }
        return original(update);
      });

      await syncService.syncNow();

      expect(overlapping?.error).toBe('Sync already in progress');
    });
  });

  describe('version history', () => {
    const NOTE = ID(70);

    async function noteWithVersion(tags: string[]): Promise<void> {
      await noteRepository.create(createTestNote({
      tags: [],
        id: NOTE, content: await encrypted('x'), needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')],
      }));
      const { versionRepository } = await import('./versionRepository');
      await versionRepository.createVersion(
        { ...(await noteRepository.getById(NOTE) as Note), tags, version: 1 },
        { syncedAt: NOW, reason: 'manual-sync' },
      );
    }

    it('pushes tags in the sync format, as every reader understands', async () => {
      const { encryptJSON } = await import('./crypto');
      await noteWithVersion([JSON.stringify(await encryptJSON(['a', 'b'], masterKey))]);
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes[0].versions[0].tags).toHaveLength(2);
      expect(await decryptTags(pushes[0].versions[0].tags, masterKey)).toEqual(['a', 'b']);
    });

    it('still pushes the note if one version can\'t be read', async () => {
      await noteWithVersion(['not json']);
      serve(() => ({}));

      await syncService.syncNow();

      expect(pushes[0].notes).toHaveLength(1);
      expect(pushes[0].versions).toEqual([]);
    });

    it.each([
      ['one ciphertext per tag, from iOS or the TUI', async () => {
        const one = async (t: string) => JSON.stringify(await cryptoService.encryptText(JSON.stringify(t), masterKey));
        return [await one('a'), await one('b')];
      }],
      ['one blob, from web or Android', async () => {
        const { encryptJSON } = await import('./crypto');
        return [JSON.stringify(await encryptJSON(['a', 'b'], masterKey))];
      }],
    ])('reads tags stored as %s', async (_name, tags) => {
      const version = {
        versionKey: `${NOTE}:1`, noteId: NOTE, version: 1, createdAt: NOW, syncedAt: NOW,
        content: await encrypted('old'), tags: await tags(), attachments: [], reason: 'sync',
      };
      serve(() => ({ versions: [version] as never }));

      await syncService.syncNow();

      const { versionRepository } = await import('./versionRepository');
      const stored = await versionRepository.getVersion(NOTE, 1);
      expect(stored?.tags).toHaveLength(1);
      expect(await decryptTags(stored?.tags, masterKey)).toEqual(['a', 'b']);
    });
  });

  describe('a note whose tags cannot be read', () => {
    it('is set aside, and does not stop the rest of its batch', async () => {
      await noteRepository.create(createTestNote({
        id: ID(80), content: await encrypted('x'), tags: ['not json'], needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')],
      }));
      await noteRepository.create(createTestNote({
      tags: [],
        id: ID(81), content: await encrypted('y'), needsSync: true,
        contentHash: HASH('b'), parentHash: null, hashChain: [HASH('b')],
      }));
      serve(() => ({}), body => ({ accepted: body.notes.map(n => ({ id: n.id })) }));

      await syncService.syncNow();

      expect(pushes[0].notes.map(n => n.id)).toEqual([ID(81)]);
      expect((await noteRepository.getById(ID(80)))?.needsSync).toBe(true);
      expect((await syncRepository.getNoteSyncMetadata(ID(80)))?.lastSyncStatus).toBe('error');
    });
  });

  describe('disconnecting', () => {
    function serveRevoke(status: number): { calls: string[] } {
      const seen = { calls: [] as string[] };
      server.use(http.delete(`${ENDPOINT}/api/v1/sync/device`, ({ request }) => {
        seen.calls.push(request.headers.get('Authorization') ?? '');
        return new HttpResponse(null, { status });
      }));
      return seen;
    }

    it('revokes the device while it still has the key to', async () => {
      const seen = serveRevoke(204);

      expect(await syncService.disconnect()).toEqual({ revoked: true });

      expect(seen.calls).toEqual(['Bearer key']);
      expect(await metadata()).toBeNull();
    });

    it('still disconnects if the server refuses, and says so', async () => {
      serveRevoke(500);

      expect(await syncService.disconnect()).toEqual({ revoked: false });

      expect(await metadata()).toBeNull();
    });

    it('still disconnects if the server cannot be reached', async () => {
      server.use(http.delete(`${ENDPOINT}/api/v1/sync/device`, () => HttpResponse.error()));

      expect(await syncService.disconnect()).toEqual({ revoked: false });

      expect(await metadata()).toBeNull();
    });
  });

  describe('a note permanently deleted on another device', () => {
    it('leaves nothing behind here: versions, sync state or blobs', async () => {
      const { versionRepository } = await import('./versionRepository');
      const { attachmentRepository } = await import('./attachmentRepository');
      const attachment = { id: ID(91), filename: 'f', mimeType: 'image/png', size: 1, data: ID(91) };
      await attachmentRepository.storeBlob(ID(91), new Uint8Array([1]).buffer);
      const note = createTestNote({ id: ID(90), tags: [], content: await encrypted('x'), needsSync: false, syncedAt: NOW, attachments: [attachment] });
      await noteRepository.create(note);
      await versionRepository.createVersion({ ...note, version: 1 }, { syncedAt: NOW, reason: 'manual-sync' });
      await syncRepository.updateNoteSyncMetadata(ID(90), { noteId: ID(90), lastSyncStatus: 'synced' });
      serve(() => ({ deletions: [{ id: ID(90), deletedAt: NOW }] }));

      await syncService.syncNow();

      expect(await noteRepository.getById(ID(90))).toBeFalsy();
      expect(await versionRepository.getVersionsForNote(ID(90))).toEqual([]);
      expect(await syncRepository.getNoteSyncMetadata(ID(90))).toBeNull();
      expect(await attachmentRepository.getBlob(ID(91))).toBeNull();
    });
  });

  describe('a permanent deletion from another device', () => {
    const MUCH_LATER = '2026-11-05T03:00:00.000Z';
    const blob = { id: ID(91), filename: 'f', mimeType: 'image/png', size: 1, data: ID(91) };
    const stored = async () => await noteRepository.getById(ID(1)) as Note;

    /** A note the server has, with a version and an attachment, in agreement unless overridden */
    async function noteHere(overrides: Partial<Note> = {}): Promise<void> {
      await attachmentRepository.storeBlob(blob.id, new Uint8Array([1]).buffer);
      const note = createTestNote({
        id: ID(1), tags: [], content: await encrypted('x'), attachments: [blob], createdAt: NOW, modifiedAt: NOW, syncedAt: NOW,
        needsSync: false, contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')], ...overrides,
      });
      await noteRepository.create(note);
      await versionRepository.createVersion({ ...note, version: 1 }, { syncedAt: NOW, reason: 'manual-sync' });
    }

    /**
     * A server that has recorded the note as deleted, and treats a push of it as the real
     * one does: an edit later than the deletion brings the note back, and any other is
     * skipped. While it is `busy`, pushes fail and pulls don't.
     */
    function serverThatDeleted(deletedAt: string, duringPull?: () => Promise<unknown>) {
      const state = { tombstone: deletedAt as string | undefined, busy: false };
      serve(() => ({ deletions: state.tombstone ? [{ id: ID(1), deletedAt: state.tombstone }] : [] }), body => {
        if (state.busy) throw new Error('busy');
        const [note] = body.notes;
        if (!note) return {};
        if (state.tombstone && Date.parse(note.modifiedAt) <= Date.parse(state.tombstone)) return { skippedDeleted: [note.id] };
        state.tombstone = undefined;
        return { accepted: [{ id: note.id, serverVersion: 2, syncedAt: LATER }] };
      });
      if (duringPull) {
        server.use(http.post(`${ENDPOINT}/api/v1/sync/pull`, async () => {
          await duringPull();
          return HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW, deletions: [{ id: ID(1), deletedAt }] });
        }, { once: true }));
      }
      return state;
    }

    async function expectKeptWhole(): Promise<void> {
      expect(await stored()).toMatchObject({ deleted: false, needsSync: true });
      expect(await versionRepository.getVersionsForNote(ID(1))).toHaveLength(1);
      expect(await attachmentRepository.getBlob(blob.id)).not.toBeNull();
    }

    /** A file that a version of a note has, and the note itself doesn't */
    async function onlyInVersion(noteId: string, fileId: string): Promise<void> {
      await attachmentRepository.storeBlob(fileId, new Uint8Array([1]).buffer);
      await versionRepository.createVersion(
        createTestNote({ id: noteId, tags: [], content: await encrypted('old'), attachments: [{ ...blob, id: fileId, data: fileId }], version: 2 }),
        { syncedAt: NOW, reason: 'manual-sync' },
      );
    }

    it("deletes the files that only the note's versions had, but not another note's", async () => {
      await noteHere();
      await onlyInVersion(ID(1), ID(92));
      await onlyInVersion(ID(1), ID(93));
      await noteRepository.create(createTestNote({ id: ID(2), tags: [], content: await encrypted('y'), needsSync: false, syncedAt: NOW }));
      await onlyInVersion(ID(2), ID(93));
      serverThatDeleted(LATER);

      await syncService.syncNow();

      expect(await noteRepository.getById(ID(1))).toBeNull();
      expect(await attachmentRepository.listAllIds()).toEqual([ID(93)]);
    });

    it('deletes the files of versions whose note had already gone', async () => {
      await onlyInVersion(ID(1), ID(92));
      serverThatDeleted(LATER);

      await syncService.syncNow();

      expect(await versionRepository.getVersionsForNote(ID(1))).toEqual([]);
      expect(await attachmentRepository.listAllIds()).toEqual([]);
    });

    it('keeps a note with unsent changes, and pushes it', async () => {
      await noteHere({ needsSync: true, modifiedAt: MUCH_LATER });
      const remote = serverThatDeleted(LATER);
      remote.busy = true;

      await syncService.syncNow();

      await expectKeptWhole();

      remote.busy = false;
      pushes = [];
      await syncService.syncNow();

      expect(pushes.flatMap(push => push.notes).map(note => note.id)).toEqual([ID(1)]);
      expect(remote.tombstone).toBeUndefined();
      expect(await stored()).toMatchObject({ deleted: false, needsSync: false });
    });

    it('keeps a note never pushed, even if it is not marked', async () => {
      await noteHere({ syncedAt: undefined });
      serverThatDeleted(LATER).busy = true;

      await syncService.syncNow();

      expect((await stored()).deleted).toBe(false);
    });

    it('deletes a note with nothing unsent', async () => {
      await noteHere();
      serverThatDeleted(LATER);

      await syncService.syncNow();

      expect(await stored()).toBeNull();
      expect(await versionRepository.getVersionsForNote(ID(1))).toEqual([]);
      expect(await attachmentRepository.getBlob(blob.id)).toBeNull();
    });

    it('a change made while the pull was in flight is kept', async () => {
      await noteHere();
      const remote = serverThatDeleted(LATER, async () => {
        await noteRepository.update({ ...await stored(), modifiedAt: MUCH_LATER, contentHash: HASH('z') }, false);
      });

      await syncService.syncNow();

      await expectKeptWhole();
      expect((await stored()).contentHash).toBe(HASH('z'));

      await syncService.syncNow();
      expect(remote.tombstone).toBeUndefined();
    });

    it('a binned note with nothing unsent is deleted, though the binning itself was not sent', async () => {
      // The last edit sent leaves the hash before it behind as serverHash
      await noteHere({ serverHash: HASH('9') });
      await noteRepository.softDelete(ID(1));
      expect((await stored()).needsSync).toBe(true);
      serverThatDeleted(LATER).busy = true;

      await syncService.syncNow();

      expect(await stored()).toBeNull();
    });

    it('a binned note with an unsent edit stays in the bin', async () => {
      await noteHere({ needsSync: true, contentHash: HASH('z'), serverHash: HASH('a') });
      await noteRepository.softDelete(ID(1));
      await noteRepository.update({ ...await stored(), modifiedAt: NOW }, false);
      const remote = serverThatDeleted(LATER);

      await syncService.syncNow();
      expect(await stored()).toMatchObject({ deleted: true, contentHash: HASH('z'), needsSync: true });

      await syncService.syncNow();
      expect(remote.tombstone).toBeUndefined();
      expect(await stored()).toMatchObject({ deleted: true, needsSync: false });
    });

    it('keeps the local side of a conflict, which is unsent though it is not marked', async () => {
      await noteHere();
      await syncRepository.updateNoteSyncMetadata(ID(1), { noteId: ID(1), lastSyncStatus: 'conflict' });
      serverThatDeleted(LATER);

      await syncService.syncNow();

      expect((await stored()).deleted).toBe(false);
      expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.lastSyncStatus).toBe('conflict');
    });

    const sentNotes = () => pushes.flatMap(push => push.notes);

    it('a note with unsent changes refused as deleted is sent again and comes back', async () => {
      await noteHere({ needsSync: true });
      const remote = serverThatDeleted(LATER);
      const before = await stored();

      await syncService.syncNow();

      await expectKeptWhole();
      expect(sentNotes().map(note => note.modifiedAt)).toEqual([NOW]);

      await syncService.syncNow();

      expect(sentNotes()).toHaveLength(2);
      expect(Date.parse(sentNotes()[1].modifiedAt)).toBeGreaterThan(Date.parse(LATER));
      expect(remote.tombstone).toBeUndefined();
      const note = await stored();
      expect(note).toMatchObject({ deleted: false, needsSync: false, content: before.content, contentHash: before.contentHash });
      expect(await versionRepository.getVersionsForNote(ID(1))).toHaveLength(1);

      // An ordinary note from here on
      await syncService.syncNow();
      expect(sentNotes()).toHaveLength(2);
    });

    it('is dated again if it is only the push that says so, as when the pull is past the deletion', async () => {
      await noteHere({ needsSync: true });
      const remote = serverThatDeleted(LATER);
      server.use(http.post(`${ENDPOINT}/api/v1/sync/pull`, () =>
        HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW, deletions: [] })));

      await syncService.syncNow();
      expect(Date.parse((await stored()).modifiedAt)).toBeGreaterThan(Date.parse(LATER));

      await syncService.syncNow();
      expect(remote.tombstone).toBeUndefined();
    });

    it('comes back again if it is deleted again, later still', async () => {
      vi.useFakeTimers({ toFake: ['Date'], now: Date.parse(MUCH_LATER) });
      await noteHere({ needsSync: true });
      const remote = serverThatDeleted(LATER);

      try {
        await syncService.syncNow();
        remote.tombstone = (await stored()).modifiedAt; // As late as the note is now, so the server refuses it again
        vi.setSystemTime(Date.parse(MUCH_LATER) + 60_000);

        await syncService.syncNow();
        await syncService.syncNow();
      } finally {
        vi.useRealTimers();
      }

      expect(remote.tombstone).toBeUndefined();
      expect(await stored()).toMatchObject({ deleted: false, needsSync: false });
    });

    it('a note with nothing unsent that the server reports deleted is removed', async () => {
      await noteHere();
      serverThatDeleted(LATER);
      server.use(http.post(`${ENDPOINT}/api/v1/sync/pull`, () =>
        HttpResponse.json({ notes: [], attachments: [], versions: [], syncedAt: NOW, deletions: [] })));

      await syncService.syncNow(true); // Only a full sync sends it

      expect(sentNotes()).toHaveLength(1);
      expect(await stored()).toBeNull();
    });

    it('leaves the date of an edit that is already later than the deletion', async () => {
      await noteHere({ needsSync: true, modifiedAt: MUCH_LATER });
      serverThatDeleted(LATER).busy = true;

      await syncService.syncNow();

      expect((await stored()).modifiedAt).toBe(MUCH_LATER);
    });

    /** The device's clock is at NOW, behind the server's */
    async function withSlowClock(run: () => Promise<void>): Promise<void> {
      vi.useFakeTimers({ toFake: ['Date'], now: Date.parse(NOW) });
      try {
        await run();
      } finally {
        vi.useRealTimers();
      }
    }

    it('is dated after the deletion if this device\'s clock is behind it', () => withSlowClock(async () => {
      await noteHere({ needsSync: true });
      const remote = serverThatDeleted(LATER);

      await syncService.syncNow();

      expect((await stored()).modifiedAt).toBe(new Date(Date.parse(LATER) + 1).toISOString());

      await syncService.syncNow();
      expect(remote.tombstone).toBeUndefined();
      expect(await stored()).toMatchObject({ deleted: false, needsSync: false });
    }));

    it('is not dated after a deletion too far ahead to be believed, which the server would refuse', () => withSlowClock(async () => {
      await noteHere({ needsSync: true });
      serverThatDeleted('2027-06-01T00:00:00.000Z').busy = true;

      await syncService.syncNow();

      const { modifiedAt } = await stored();
      expect(Date.parse(modifiedAt) - Date.parse(NOW)).toBeLessThan(60_000);
    }));

    it('is never dated more than a day ahead, whatever time the server gives', () => withSlowClock(async () => {
      await noteHere({ needsSync: true });
      const farAhead = '2098-01-01T00:00:00.000Z';
      serve(() => ({ syncedAt: farAhead, deletions: [{ id: ID(1), deletedAt: farAhead }] }), () => { throw new Error('busy'); });

      await syncService.syncNow();

      expect(await stored()).toMatchObject({
        needsSync: true, modifiedAt: new Date(Date.parse(NOW) + 24 * 60 * 60 * 1000).toISOString(),
      });
    }));

    describe('of the note being typed in', () => {
      /** What the editor holds, until it is saved */
      let typed: string | null;
      let saves: number;
      let unregister: () => void;

      beforeEach(async () => {
        isLocked.set(false);
        await noteHere();
        typed = null;
        saves = 0;
        unregister = registerPendingSave(async () => {
          saves++;
          if (typed === null) return;
          await noteService.updateNote(ID(1), { content: typed });
          typed = null;
        });
      });

      afterEach(() => {
        unregister();
        isLocking.set(false);
        isLocked.set(true);
      });

      const text = async () => cryptoService.decryptText(JSON.parse((await stored()).content), masterKey);

      it('sends the text with the push', async () => {
        typed = 'typed';
        const remote = serverThatDeleted(LATER);

        await syncService.syncNow();

        expect(sentNotes().map(note => note.id)).toEqual([ID(1)]);
        expect(remote.tombstone).toBeUndefined();
        expect(await text()).toBe('typed');
      });

      it('keeps what was typed after the push', async () => {
        serverThatDeleted(LATER, async () => { typed = 'typed'; });

        await syncService.syncNow();

        await expectKeptWhole();
        expect(await text()).toBe('typed');
      });

      it('syncs all the same if the text can\'t be saved', async () => {
        unregister();
        unregister = registerPendingSave(async () => { throw new Error('no'); });
        serverThatDeleted(LATER);

        expect(await syncService.syncNow()).toEqual({ success: true });

        expect(await stored()).toBeNull();
      });

      it('leaves the text to the lock, if one has begun', async () => {
        isLocking.set(true);
        serverThatDeleted(LATER);

        await syncService.syncNow();

        expect(saves).toBe(0);
      });
    });

    describe('of a note in conflict', () => {
      const serverCopy = () => remoteNote(1, {
        modifiedAt: NOW, contentHash: HASH('c'), parentHash: HASH('a'), hashChain: [HASH('c'), HASH('a')],
      });

      /** The note has an edit here, and the server's own version of it waiting to be chosen */
      async function conflicted(): Promise<void> {
        await noteHere({ contentHash: HASH('b') });
        const remote = await serverCopy();
        await storeConflict(ID(1), {
          serverContent: remote.content, serverTags: [], serverModifiedAt: NOW, serverVersion: 3, serverAttachments: [],
          serverPinned: false, serverContentHash: HASH('c'), serverParentHash: HASH('a'), serverHashChain: [HASH('c'), HASH('a')],
        });
      }

      it('keeping the server\'s version brings the note back', async () => {
        await conflicted();
        const remote = serverThatDeleted(LATER);
        await syncService.syncNow();

        await resolveKeepServer(ID(1));

        const kept = await stored();
        expect(kept).toMatchObject({ needsSync: true, contentHash: HASH('c') });
        expect(Date.parse(kept.modifiedAt)).toBeGreaterThan(Date.parse(LATER));

        pushes = [];
        await syncService.syncNow();
        expect(pushes.flatMap(push => push.notes).map(note => note.contentHash)).toEqual([HASH('c')]);
        expect(remote.tombstone).toBeUndefined();
        expect(await stored()).toMatchObject({ deleted: false, needsSync: false });
      });

      it.each([
        ['the server\'s version', resolveKeepServer],
        ['this device\'s version', resolveKeepMine],
        ['both', resolveKeepBoth],
        ['a merge', (id: string) => resolveMerge(id, 'merged', [])],
      ])('keeping %s dates it after the deletion, if this device\'s clock is behind it', (_, resolve) => withSlowClock(async () => {
        await conflicted();
        serverThatDeleted(LATER);
        await syncService.syncNow();

        await resolve(ID(1));

        expect(await stored()).toMatchObject({ needsSync: true, modifiedAt: new Date(Date.parse(LATER) + 1).toISOString() });
      }));

      it('keeping the server\'s version has nothing to send once the server has the note again', async () => {
        await conflicted();
        serverThatDeleted(LATER);
        await syncService.syncNow();
        const back = await serverCopy();
        serve(() => ({ notes: [back] }));
        await syncService.syncNow();

        await resolveKeepServer(ID(1));

        expect(await stored()).toMatchObject({ needsSync: false, modifiedAt: NOW });
      });
    });

    it('shows the note with its new date in the list', async () => {
      await noteHere({ needsSync: true });
      serverThatDeleted(LATER);

      await syncService.syncNow();

      expect(get(appNotes).map(note => note.modifiedAt)).toEqual([(await stored()).modifiedAt]);
    });
  });

  describe('a pull that deletes a large part of the vault', () => {
    /** Nothing authenticates the deletions list, so this is all that bounds the damage */
    async function vaultOf(count: number, overrides: Partial<Note> = {}): Promise<void> {
      for (let n = 1; n <= count; n++) {
        await noteRepository.create(createTestNote({ id: ID(n), tags: [], content: await encrypted('x'), needsSync: false, syncedAt: NOW, ...overrides }));
      }
    }

    const deletionsOf = (count: number) => Array.from({ length: count }, (_, i) => ({ id: ID(i + 1), deletedAt: NOW }));

    it('moves them to the recycle bin, where they can be restored, and says so', async () => {
      const error = vi.spyOn(toast, 'error');
      await vaultOf(30);
      serve(() => ({ deletions: deletionsOf(30) }));

      await syncService.syncNow();

      const notes = await noteRepository.getAll();
      expect(notes).toHaveLength(30);
      expect(notes.every(note => note.deleted)).toBe(true);
      expect(error).toHaveBeenCalledWith('sync.massDeletionHeld');
    });

    it('marks them with this device\'s clock, so the server can\'t have them purged at once', async () => {
      await vaultOf(30);
      serve(() => ({ deletions: deletionsOf(30) }));

      await syncService.syncNow();

      const [note] = await noteRepository.getAll();
      expect(Date.now() - Date.parse(note.deletedAt as string)).toBeLessThan(60_000);
    });

    it('cannot be got round by asking again, which would delete them from the bin', async () => {
      await vaultOf(30);
      serve(() => ({ deletions: deletionsOf(30) }));

      await syncService.syncNow();
      await syncService.syncNow();

      expect(await noteRepository.getAll()).toHaveLength(30);
    });

    it('lets a note restored from the bin be deleted again in the ordinary way', async () => {
      await vaultOf(30);
      serve(() => ({ deletions: deletionsOf(30) }));
      await syncService.syncNow();
      await noteRepository.restore(ID(1));
      serve(() => ({ deletions: deletionsOf(1) }), body => ({ accepted: body.notes.map(n => ({ id: n.id, serverVersion: 2, syncedAt: LATER })) }));

      await syncService.syncNow();

      expect(await noteRepository.getById(ID(1))).toBeFalsy();
    });

    it('applies an ordinary deletion straight away', async () => {
      await vaultOf(30);
      serve(() => ({ deletions: deletionsOf(3) }));

      await syncService.syncNow();

      expect(await noteRepository.getAll()).toHaveLength(27);
    });

    it('does not mistake emptying a bin for one, because those notes are in the bin here too', async () => {
      await vaultOf(30, { deleted: true, deletedAt: NOW });
      serve(() => ({ deletions: deletionsOf(30) }));

      await syncService.syncNow();

      expect(await noteRepository.getAll()).toHaveLength(0);
    });

    it('counts across pages', async () => {
      await vaultOf(40);
      await onCursor('c0');
      serve((_, index) => (index < 3
        ? { hasMore: true, nextCursor: `c${index + 1}`, deletions: deletionsOf(40).slice(index * 8, index * 8 + 8) }
        : { nextCursor: 'done', deletions: deletionsOf(40).slice(24) }));

      await syncService.syncNow();

      expect((await noteRepository.getAll()).length).toBeGreaterThanOrEqual(16);
    });
  });

  describe('skippedDeleted', () => {
    async function dirtyNote(n: number, overrides: Partial<Note> = {}): Promise<void> {
      await noteRepository.create(createTestNote({
        tags: [], id: ID(n), content: await encrypted('x'), needsSync: true,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')], ...overrides,
      }));
    }

    /** One the server has as it is here, which only a full sync sends */
    const syncedNote = (n: number) => dirtyNote(n, { needsSync: false, syncedAt: NOW });

    const live = async () => (await noteRepository.getAllNonDeleted()).map(note => note.id);

    it('drops a note with nothing unsent that a full sync sent, even if no pull will say so', async () => {
      await syncedNote(1);
      await onCursor('c1');
      serve(() => ({ nextCursor: 'c1' }), () => ({ skippedDeleted: [ID(1)] }));

      await syncService.syncNow(true);

      expect(await noteRepository.getById(ID(1))).toBeFalsy();
    });

    it('keeps a note edited since it was sent, which is later than the deletion', async () => {
      await dirtyNote(1);
      await onCursor('c1');
      serve(() => ({ nextCursor: 'c1' }), () => ({ skippedDeleted: [ID(1)] }));
      const push = pushToServerThenEdit(ID(1));

      await syncService.syncNow();
      await push;

      const note = await noteRepository.getById(ID(1));
      expect(note?.needsSync).toBe(true);
      expect(note?.deleted).toBe(false);
    });

    /** Edits a note the moment the server has its copy, as a person typing during a sync would */
    function pushToServerThenEdit(id: string): Promise<void> {
      return new Promise(resolve => {
        const pull = async ({ request }: { request: Request }) => {
          const body = await request.json() as SyncPushRequest;
          pushes.push(body);
          const note = await noteRepository.getById(id);
          await noteRepository.update({ ...note!, modifiedAt: LATER, contentHash: HASH('z') }, false, true);
          resolve();
          return HttpResponse.json({ accepted: [], rejected: [], skippedDeleted: [id] });
        };
        server.use(http.post(`${ENDPOINT}/api/v1/sync/push`, pull));
      });
    }

    it('means nothing from an older server, which does not send it', async () => {
      await dirtyNote(1);
      serve(() => ({}), body => ({ accepted: body.notes.map(n => ({ id: n.id, serverVersion: 1, syncedAt: NOW })) }));

      await syncService.syncNow();

      expect(await live()).toEqual([ID(1)]);
    });

    it('ignores a note it did not send, and anything that is not an id', async () => {
      await dirtyNote(1);
      await dirtyNote(2, { needsSync: false, syncedAt: NOW });
      serve(() => ({}), () => ({ skippedDeleted: [ID(2), 'not an id' as never] }));

      await syncService.syncNow();

      expect((await live()).sort()).toEqual([ID(1), ID(2)]);
    });

    it('holds them in the bin past the limit, as a pull would, so a server cannot wipe a device this way', async () => {
      const ids = Array.from({ length: 12 }, (_, i) => i + 1);
      for (const n of ids) await syncedNote(n);
      await onCursor('c1');
      const error = vi.spyOn(toast, 'error');
      serve(() => ({ nextCursor: 'c1' }), body => ({ skippedDeleted: body.notes.map(n => n.id) }));

      await syncService.syncNow(true);

      const notes = await noteRepository.getAll();
      expect(notes).toHaveLength(12);
      expect(notes.every(note => note.deleted && !note.needsSync)).toBe(true);
      expect(error).toHaveBeenCalledWith('sync.massDeletionHeld');
    });

    it('does not send a held note again', async () => {
      const ids = Array.from({ length: 12 }, (_, i) => i + 1);
      for (const n of ids) await syncedNote(n);
      await onCursor('c1');
      serve(() => ({ nextCursor: 'c1' }), body => ({ skippedDeleted: body.notes.map(n => n.id) }));

      await syncService.syncNow(true);
      pushes = [];
      await syncService.syncNow();

      expect(pushes).toEqual([]);
      expect((await noteRepository.getAll()).filter(note => note.deletionHeld)).toHaveLength(12);
    });

    it('takes the note out of the list', async () => {
      await syncedNote(1);
      await onCursor('c1');
      appNotes.set([{ id: ID(1) } as never]);
      serve(() => ({ nextCursor: 'c1' }), () => ({ skippedDeleted: [ID(1)] }));

      await syncService.syncNow(true);

      expect(get(appNotes)).toEqual([]);
    });
  });

  describe('a pull that only deletes', () => {
    it('takes the note out of the list', async () => {
      await noteRepository.create(createTestNote({ tags: [], id: ID(1), content: await encrypted('x'), needsSync: false, syncedAt: NOW }));
      await onCursor('c1');
      appNotes.set([{ id: ID(1) } as never]);
      serve(() => ({ nextCursor: 'c2', deletions: [{ id: ID(1), deletedAt: LATER }] }));

      await syncService.syncNow();

      expect(get(appNotes)).toEqual([]);
    });
  });

  describe('a clock over a day ahead of the server', () => {
    const DAY = 24 * 60 * 60 * 1000;
    const ahead = (ms: number) => new Date(Date.parse(NOW) + ms).toISOString();
    const clockNotices = (spy: { mock: { calls: unknown[][] } }) =>
      spy.mock.calls.filter(([message]) => message === 'sync.clockAhead');

    // The stub server's time is fixed, so the device's has to be too. A test note is
    // stamped with the current time, which a day after NOW looks a day ahead of the server.
    // Tests elsewhere can raise the notice too, and its rate limit would swallow the
    // next one, so it starts clear as well as ending that way.
    const clearClockNotice = () => {
      (syncService as unknown as { clockNoticeAt: number }).clockNoticeAt = 0;
    };

    beforeEach(() => {
      vi.useFakeTimers({ toFake: ['Date'], now: Date.parse(NOW) });
      clearClockNotice();
    });

    afterEach(() => {
      vi.useRealTimers();
      clearClockNotice();
    });

    async function noteDated(modifiedAt: string, overrides: Partial<Note> = {}): Promise<void> {
      await noteRepository.create(createTestNote({
        tags: [], id: ID(1), content: await encrypted('x'), needsSync: true, modifiedAt,
        contentHash: HASH('a'), parentHash: null, hashChain: [HASH('a')], ...overrides,
      }));
    }

    const skippedForItsTime = () => ({ errors: ['Note skipped: modifiedAt is more than 24 hours ahead'] });

    it('is reported when the server skips a note for it, and the note stays to send again', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(ahead(DAY + 60_000));
      serve(() => ({}), skippedForItsTime);

      const result = await syncService.syncNow();

      expect(result.success).toBe(true);
      expect(clockNotices(error)).toHaveLength(1);
      expect((await noteRepository.getById(ID(1)))?.needsSync).toBe(true);
    });

    it('is judged against the server, because the device is the one in doubt', async () => {
      const error = vi.spyOn(toast, 'error');
      // Long past by this machine's clock, and still a day ahead of this server's
      const serverTime = '2001-01-01T00:00:00.000Z';
      await noteDated('2001-01-03T00:00:00.000Z');
      serve(() => ({ syncedAt: serverTime }), skippedForItsTime);

      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(1);
    });

    it('looks at every time the server checks', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(NOW, { createdAt: ahead(2 * DAY) });
      serve(() => ({}), skippedForItsTime);

      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(1);
    });

    it('says nothing for a note within the day', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(ahead(DAY - 60_000));
      serve(() => ({}));

      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(0);
    });

    it('says nothing if the server took the note, as an older one does', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(ahead(2 * DAY));
      serve(() => ({}), body => ({ accepted: body.notes.map(n => ({ id: n.id, serverVersion: 1, syncedAt: NOW })) }));

      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(0);
    });

    it('says nothing for a note it was told is deleted', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(ahead(2 * DAY));
      serve(() => ({}), () => ({ skippedDeleted: [ID(1)] }));

      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(0);
    });

    it('does not repeat itself on every sync', async () => {
      const error = vi.spyOn(toast, 'error');
      await noteDated(ahead(2 * DAY));
      serve(() => ({}), skippedForItsTime);

      await syncService.syncNow();
      await syncService.syncNow();

      expect(clockNotices(error)).toHaveLength(1);
    });

    describe('for a saved search', () => {
      async function searchDated(modifiedAt: string) {
        const { getDB, STORES } = await import('./db');
        await getDB().put(STORES.SAVED_SEARCHES, {
          id: ID(9), name: await encrypted('n'), query: await encrypted('q'), order: 0,
          createdAt: NOW, modifiedAt, deleted: false, version: 1, needsSync: true,
        });
      }

      it('is reported, and the search stays to send again', async () => {
        const { savedSearchRepository } = await import('./savedSearchRepository');
        const error = vi.spyOn(toast, 'error');
        await searchDated(ahead(2 * DAY));
        serve(() => ({}), () => ({ errors: ['Saved search skipped: modifiedAt is more than 24 hours ahead'] }));

        await syncService.syncNow();

        expect(clockNotices(error)).toHaveLength(1);
        expect(await savedSearchRepository.getAllNeedingSync()).toHaveLength(1);
      });

      it('is marked synced when the server skipped nothing', async () => {
        const { savedSearchRepository } = await import('./savedSearchRepository');
        await searchDated(NOW);
        serve(() => ({}));

        await syncService.syncNow();

        expect(await savedSearchRepository.getAllNeedingSync()).toHaveLength(0);
      });
    });
  });

  describe('live updates', () => {
    class FakeEventSource {
      static instances: FakeEventSource[] = [];
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 2;

      readyState = FakeEventSource.CONNECTING;
      onopen: (() => void) | null = null;
      onerror: ((event: unknown) => void) | null = null;

      constructor(public url: string) {
        FakeEventSource.instances.push(this);
      }

      addEventListener() {}

      close() {
        this.readyState = FakeEventSource.CLOSED;
      }

      /** What a browser does when connecting gets anything but a 200 */
      refuse() {
        this.readyState = FakeEventSource.CLOSED;
        this.onerror?.({});
      }
    }

    let tokenRequests: number;
    let tokenStatus: number;

    beforeEach(() => {
      FakeEventSource.instances = [];
      tokenRequests = 0;
      tokenStatus = 200;
      vi.stubGlobal('EventSource', FakeEventSource);
      serve(() => ({}));
      server.use(http.get(`${ENDPOINT}/api/v1/sync/events/token`, () => {
        tokenRequests++;
        return tokenStatus === 200
          ? HttpResponse.json({ token: `token-${tokenRequests}`, expires_in: 300 })
          : HttpResponse.json({ error: 'no' }, { status: tokenStatus });
      }));
    });

    afterEach(() => {
      syncService.disconnectFromSyncEvents();
      syncService.disableAutoSync();
      vi.useRealTimers();
      vi.unstubAllGlobals();
    });

    const stream = () => FakeEventSource.instances.at(-1)!;
    // On real time: the token request can outlast any fixed number of event-loop turns
    const waitFor = (check: () => boolean) =>
      vi.waitFor(() => expect(check()).toBe(true), { timeout: 15_000, interval: 5 });

    it('asks for a new token when the server refuses the stream', async () => {
      await syncService.connectToSyncEvents();
      expect(stream().url).toContain('token=token-1');

      vi.useFakeTimers({ toFake: ['setTimeout'] });
      stream().refuse();
      vi.runOnlyPendingTimers();
      vi.useRealTimers();

      await waitFor(() => FakeEventSource.instances.length === 2);
      expect(stream().url).toContain('token=token-2');
    });

    it('stops, and says the device was removed, if the new token is refused with a 401', async () => {
      const error = vi.spyOn(toast, 'error');
      syncService.enableAutoSync(5);
      await syncService.connectToSyncEvents();
      tokenStatus = 401;

      vi.useFakeTimers({ toFake: ['setTimeout'] });
      stream().refuse();
      vi.runOnlyPendingTimers();
      vi.useRealTimers();

      await waitFor(() => tokenRequests === 2 && error.mock.calls.length > 0);
      expect(error).toHaveBeenCalledWith('sync.deviceRevoked');
      expect(syncService.isAutoSyncEnabled()).toBe(false);
      expect(FakeEventSource.instances).toHaveLength(1);
    });

    it('stops, and says the account is disabled, if it is refused with a 403', async () => {
      const error = vi.spyOn(toast, 'error');
      syncService.enableAutoSync(5);
      tokenStatus = 403;

      await syncService.connectToSyncEvents();

      expect(error).toHaveBeenCalledWith('sync.accountDisabled');
      expect(syncService.isAutoSyncEnabled()).toBe(false);
      expect(FakeEventSource.instances).toHaveLength(0);
    });

    it('falls back to periodic sync if the token cannot be had for any other reason', async () => {
      const error = vi.spyOn(toast, 'error');
      tokenStatus = 503;

      await syncService.connectToSyncEvents();

      expect(error).not.toHaveBeenCalled();
      expect(FakeEventSource.instances).toHaveLength(0);
      expect((syncService as unknown as { sseFailedOver: boolean }).sseFailedOver).toBe(true);
    });
  });

  describe('a version from the server', () => {
    async function pulledVersion(overrides: Record<string, unknown> = {}) {
      const { versionRepository } = await import('./versionRepository');
      const version = {
        versionKey: `${ID(1)}:3`, noteId: ID(1), version: 3, createdAt: NOW, syncedAt: NOW,
        content: await encrypted('old text'), tags: [], attachments: [], reason: 'sync',
        contentHash: HASH('d'), parentHash: HASH('e'), showPreview: true, color: 'red', ...overrides,
      };
      serve(() => ({ versions: [version as never] }));

      await syncService.syncNow();

      return versionRepository.getVersion(ID(1), 3);
    }

    it('keeps its hashes, or a later push would send it without them', async () => {
      const stored = await pulledVersion();

      expect(stored?.contentHash).toBe(HASH('d'));
      expect(stored?.parentHash).toBe(HASH('e'));
    });

    it('keeps its own date, not the time it arrived', async () => {
      expect((await pulledVersion())?.createdAt).toBe(NOW);
    });

    it('keeps its colour', async () => {
      expect((await pulledVersion())?.color).toBe('red');
    });

    it('takes no preview setting, which stays per device so that a server cannot turn one on', async () => {
      expect((await pulledVersion())?.showPreview).toBeUndefined();
    });
  });

  // From a backup, or from when this device was in a sealed account
  describe('versions whose key is not made from their number', () => {
    const row = async (version: number, text: string, more: Partial<NoteVersion> = {}): Promise<NoteVersion> => ({
      versionKey: `${ID(1)}:${version}`, noteId: ID(1), version, createdAt: `2026-01-0${version}T00:00:00.000Z`, syncedAt: NOW,
      content: await encrypted(text), tags: [], attachments: [], reason: 'manual-sync', contentHash: HASH('d'), parentHash: null, ...more,
    });
    const accepts = (request: SyncPushRequest) => ({ accepted: request.notes.map(({ id }) => ({ id, syncedAt: NOW })), rejected: [] });
    async function vault(...rows: NoteVersion[]) {
      await noteRepository.create(createTestNote({ id: ID(1), tags: [], content: await encrypted('now'), version: 4, needsSync: true }));
      for (const version of rows) await getDB().put(STORES.NOTE_VERSIONS, version);
    }

    it('are the only ones that a push treats differently', async () => {
      const [one, two] = [await row(1, 'one', { color: 'red' }), await row(2, 'two', { syntaxLanguage: 'css', wordWrap: true })];
      await vault(one, two);
      serve(() => ({}), accepts);

      await syncService.syncNow();

      const { color: _color, ...wire } = one;
      expect(pushes[0].versions).toEqual([two, wire]);
      expect(await versionRepository.getVersionsForNote(ID(1))).toEqual([two, one]);
    });

    it('stay on this device, whole, and can be restored', async () => {
      const rows = [
        await row(3, 'keyed'), await row(3, 'shared', { versionKey: ID(900), extra: 'x' }), await row(2, 'alone', { versionKey: ID(901) }),
        await row(1, 'renumbered', { versionKey: `${ID(1)}:7` }),
      ];
      await vault(...rows);
      const before = await versionRepository.getVersionsForNote(ID(1));
      serve(() => ({ versions: pushes.flatMap(push => push.versions) }), accepts);

      await syncService.syncNow();
      await noteRepository.amend(ID(1), note => { note.needsSync = true; });
      await syncService.syncNow();

      expect(pushes.map(push => push.versions.map(version => version.versionKey))).toEqual([[`${ID(1)}:3`], [`${ID(1)}:3`]]);
      expect(before).toHaveLength(4);
      expect(await versionRepository.getVersionsForNote(ID(1))).toEqual(before);
      await noteService.restoreNoteVersion(ID(1), ID(900));
      expect((await noteService.getNote(ID(1)))?.content).toBe('shared');
    });

    it('do not keep out one from the server that has their number', async () => {
      await vault(await row(3, 'mine', { versionKey: ID(900) }));
      const theirs = await row(3, 'theirs');
      serve(() => ({ versions: [theirs as never] }), accepts);

      await syncService.syncNow();
      await syncService.syncNow();

      expect((await versionRepository.getVersionsForNote(ID(1))).map(version => [version.versionKey, version.content]).sort())
        .toEqual([[`${ID(1)}:3`, theirs.content], [ID(900), expect.any(String)]]);
    });
  });

  it('a deletion takes a note that was held once and is out of the bin again', async () => {
    // Restored in a sealed account, which keeps the mark until a server takes the note, and then left
    await noteRepository.create(createTestNote({ id: ID(1), tags: [], content: await encrypted('x'), deletionHeld: true, needsSync: false, syncedAt: NOW }));
    serve(() => ({ deletions: [{ id: ID(1), deletedAt: LATER }] }));
    await syncService.syncNow();
    expect(await noteRepository.getById(ID(1))).toBeNull();
  });

  describe('a pulled note whose blob has not arrived', () => {
    it('keeps the reference, and takes the blob when the unchanged note comes again with it', async () => {
      const { attachmentRepository } = await import('./attachmentRepository');
      const attachment = { id: ID(71), filename: 'f', mimeType: 'image/png', size: 3, data: ID(71) };
      const note = await remoteNote(1, { attachments: [attachment] });
      serve((_, index) => ({ notes: [note], attachments: index === 0 ? [] : [{ id: ID(71), data: 'AQID' }] }));

      await syncService.syncNow();
      expect((await noteRepository.getById(ID(1)))?.attachments).toEqual([attachment]);
      expect(await attachmentRepository.getBlob(ID(71))).toBeNull();

      await syncService.syncNow();
      expect(pulls[1].knownAttachmentIds).toEqual([]);
      expect(new Uint8Array(await attachmentRepository.getBlob(ID(71)) as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3]));
      expect((await noteRepository.getById(ID(1)))?.attachments).toEqual([attachment]);
    });
  });

  describe('an attachment that cannot be stored', () => {
    it('is reported, as the next pull will not send it again', async () => {
      const { attachmentRepository } = await import('./attachmentRepository');
      const { rejectedRemoteRecords } = await import('./vaultHealthService');
      rejectedRemoteRecords.set([]);
      vi.spyOn(attachmentRepository, 'storeBlob').mockRejectedValue(new Error('quota'));
      serve(() => ({ attachments: [{ id: ID(70), data: 'AAAA' }] }));

      await syncService.syncNow();

      expect(get(rejectedRemoteRecords).map(record => record.kind)).toContain('attachment');
    });
  });

  describe('the inbox', () => {
    const item = { id: ID(50), content: 'x', tags: [], createdAt: NOW, sizeBytes: 1 };

    describe('after a delete that failed', () => {
      let deletes: number;
      let deleteStatus: number;

      beforeEach(() => {
        deletes = 0;
        deleteStatus = 500;
      });

      const serveInbox = () => {
        serve(() => ({ inboxItems: [item] }));
        server.use(http.delete(`${ENDPOINT}/api/v1/inbox/${item.id}`, () => {
          deletes++;
          return new HttpResponse(null, { status: deleteStatus });
        }));
      };

      async function acceptWhileDeleteFails() {
        const { inboxService } = await import('./inboxService');
        inboxItems.set([item]);
        await inboxService.acceptItem(item);
      }

      it('does not offer the item again', async () => {
        serveInbox();
        await acceptWhileDeleteFails();

        await syncService.syncNow();

        expect(get(inboxItems)).toEqual([]);
      });

      it('tries the delete again on each sync, and stops once it works', async () => {
        serveInbox();
        await acceptWhileDeleteFails();
        expect(deletes).toBe(1);

        await syncService.syncNow();
        expect(deletes).toBe(2);

        deleteStatus = 204;
        await syncService.syncNow();
        expect(deletes).toBe(3);
        expect((await metadata())?.acceptedInboxIds ?? []).toEqual([]);

        await syncService.syncNow();
        expect(deletes).toBe(3);
      });

      it('counts an item already gone from the server as done', async () => {
        serveInbox();
        await acceptWhileDeleteFails();
        deleteStatus = 404;

        await syncService.syncNow();

        expect((await metadata())?.acceptedInboxIds ?? []).toEqual([]);
      });

      it('does not stop a sync', async () => {
        serveInbox();
        await acceptWhileDeleteFails();

        expect((await syncService.syncNow()).success).toBe(true);
      });
    });

    it('goes when the account is disconnected, as it is plaintext from that account', async () => {
      inboxItems.set([item]);

      await syncService.disconnect();

      expect(get(inboxItems)).toEqual([]);
    });

    it('is empty when a page says nothing about it, on any page', async () => {
      inboxItems.set([item]);
      const note = await remoteNote(1);
      serve(() => ({ notes: [note] }));

      await syncService.syncNow();

      expect(get(inboxItems)).toEqual([]);
    });
  });

  describe('a change made while a sync runs', () => {
    const TEXT = (attachmentId: string) => `x ![d](attachment:${attachmentId}) y`;
    const file = (text: string) => new File([text], `${text}.bin`, { type: 'application/octet-stream' });
    const stored = async (id: string) => await noteRepository.getById(id) as Note;
    const textOf = async (note: Note) => cryptoService.decryptText(JSON.parse(note.content), masterKey);
    const accept = (body: SyncPushRequest) => ({ accepted: body.notes.map(n => ({ id: n.id, syncedAt: LATER, serverVersion: 2 })) });

    afterEach(() => vi.restoreAllMocks());

    /** A note showing one attachment, as saving a drawing leaves it */
    async function noteShowingAttachment(overrides: Partial<Note> = {}): Promise<{ id: string; old: string }> {
      const attachment = await attachmentService.addAttachment(file('old'));
      const { id } = await noteService.createNote(TEXT(attachment.id), [], { attachments: [attachment] });
      await noteRepository.update({ ...await stored(id), createdAt: NOW, modifiedAt: NOW, ...overrides }, false, true);
      return { id, old: attachment.id };
    }

    /**
     * Run a change at the worst moment: after the sync has read the note and settled what
     * to write, just before it writes. Whatever the sync writes notes with is held up.
     */
    function beforeTheSyncWrites(change: () => Promise<unknown>): { ran: () => boolean } {
      let ran = false;
      for (const method of ['update', 'amend', 'amendWithSyncState', 'replaceIfUnchanged', 'deleteUnlessUnsent', 'holdUnlessUnsent'] as const) {
        const original = (noteRepository[method] as (...args: unknown[]) => Promise<unknown>).bind(noteRepository);
        vi.spyOn(noteRepository, method).mockImplementation((async (...args: unknown[]) => {
          if (!ran) {
            ran = true;
            await change();
          }
          return original(...args);
        }) as never);
      }
      return { ran: () => ran };
    }

    /** Swap the attachment before the sync writes. The result has the new id once it has run. */
    function swapBeforeTheSyncWrites(id: string, old: string): { newId?: string } {
      const swap: { newId?: string } = {};
      beforeTheSyncWrites(async () => {
        swap.newId = (await noteService.replaceAttachment(id, old, file('new'))).attachment.id;
      });
      return swap;
    }

    async function expectSwapKept(id: string, swap: { newId?: string }): Promise<Note> {
      const note = await stored(id);
      expect(swap.newId).toBeDefined();
      expect(note.attachments.map(a => a.id)).toEqual([swap.newId]);
      expect(await textOf(note)).toBe(TEXT(swap.newId!));
      expect(note.needsSync).toBe(true);
      return note;
    }

    it('a swap during an accepted push keeps its new attachment and is pushed next time', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: true });
      const swap = swapBeforeTheSyncWrites(id, old);
      serve(() => ({}), accept);

      await syncService.syncNow();

      const note = await expectSwapKept(id, swap);
      expect(note.syncedAt).toBe(LATER);

      pushes = [];
      await syncService.syncNow();

      expect(pushes[0].notes[0].attachments.map(a => a.id)).toEqual([swap.newId]);
      expect(pushes[0].attachments.map(a => a.id)).toEqual([swap.newId]);
      expect(await stored(id)).toMatchObject({ needsSync: false, contentHash: note.contentHash });
    });

    it('a swap while the push request is out is kept too', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: true });
      const swap: { newId?: string } = {};
      serve(() => ({}), async body => {
        swap.newId ??= (await noteService.replaceAttachment(id, old, file('new'))).attachment.id;
        return accept(body);
      });

      await syncService.syncNow();

      await expectSwapKept(id, swap);
    });

    it('a swap during a pull is not overwritten by the pulled note', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      const { contentHash } = await stored(id);
      const swap = swapBeforeTheSyncWrites(id, old);
      const pulled = await remoteNote(1, { id, parentHash: contentHash, hashChain: [HASH('b'), contentHash] });
      serve(() => ({ notes: [pulled] }));

      await syncService.syncNow();

      await expectSwapKept(id, swap);
      // Two sides of a divergence, so the user is asked, as for any other unsent edit
      const state = await syncRepository.getNoteSyncMetadata(id);
      expect(state?.lastSyncStatus).toBe('conflict');
      expect(state?.conflictData?.serverContentHash).toBe(HASH('b'));
    });

    it('a swap during a refused push stays marked for the next one', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: true });
      const swap = swapBeforeTheSyncWrites(id, old);
      const content = await encrypted('theirs');
      serve(() => ({}), () => ({
        rejected: [{
          id, reason: 'conflict', serverContent: content, serverTags: [], serverModifiedAt: LATER, serverVersion: 2,
          serverAttachments: [], serverPinned: false, serverContentHash: HASH('b'), serverHashChain: [HASH('b')],
        }] as never,
      }));

      await syncService.syncNow();

      await expectSwapKept(id, swap);
      expect((await syncRepository.getNoteSyncMetadata(id))?.lastSyncStatus).toBe('conflict');
    });

    describe('the list refreshed after a sync never holds a note older than storage', () => {
      /** Swap once the refresh has read the notes, before they are decrypted and in the list */
      async function swapDuringTheRefresh(): Promise<{ id: string; swap: { newId?: string } }> {
        const { id, old } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
        const swap: { newId?: string } = {};
        const read = noteRepository.getAllNonDeleted.bind(noteRepository);
        vi.spyOn(noteRepository, 'getAllNonDeleted').mockImplementation(async () => {
          const asRead = await read();
          swap.newId ??= (await noteService.replaceAttachment(id, old, file('new'))).attachment.id;
          return asRead;
        });
        return { id, swap };
      }

      async function expectListAsStored(id: string, swap: { newId?: string }) {
        const note = await expectSwapKept(id, swap);
        const listed = get(appNotes).find(n => n.id === id);
        expect(listed?.attachments.map(a => a.id)).toEqual([swap.newId]);
        expect(listed?.content).toBe(TEXT(swap.newId!));
        expect(listed?.contentHash).toBe(note.contentHash);
        expect(get(appNotes)).toHaveLength(2);
      }

      it('after a pull', async () => {
        const { id, swap } = await swapDuringTheRefresh();
        const pulled = await remoteNote(1);
        serve(() => ({ notes: [pulled] }));

        await syncService.syncNow();

        await expectListAsStored(id, swap);
      });

      it('after a push', async () => {
        const { id, swap } = await swapDuringTheRefresh();
        await noteService.createNote('to push');
        serve(() => ({}), accept);

        await syncService.syncNow();

        await expectListAsStored(id, swap);
      });
    });

    it('a swap while a large deletion is held keeps its note out of the bin', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      for (let n = 1; n < 30; n++) {
        await noteRepository.create(createTestNote({ id: ID(n), tags: [], content: await encrypted('x'), needsSync: false, syncedAt: NOW }));
      }
      const swap = swapBeforeTheSyncWrites(id, old);
      serve(() => ({ deletions: [{ id, deletedAt: NOW }, ...Array.from({ length: 29 }, (_, i) => ({ id: ID(i + 1), deletedAt: NOW }))] }));

      await syncService.syncNow();

      expect((await expectSwapKept(id, swap)).deleted).toBe(false);
      expect((await noteRepository.getDeleted()).filter(note => note.deletionHeld)).toHaveLength(29);
    });

    it('a swap just before a deletion from another device is applied keeps the note', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      const swap = swapBeforeTheSyncWrites(id, old);
      serve(() => ({ deletions: [{ id, deletedAt: NOW }] }));

      await syncService.syncNow();

      expect((await expectSwapKept(id, swap)).deleted).toBe(false);
    });

    it('a note permanently deleted during a push stays gone when the pull returns it, and its deletion is sent', async () => {
      const { id } = await noteShowingAttachment({ needsSync: true });
      const deletion = beforeTheSyncWrites(() => noteService.permanentlyDeleteNote(id));
      const version = { noteId: id, version: 1, content: await encrypted('v'), tags: [], createdAt: NOW, syncedAt: NOW, reason: 'manual-sync', attachments: [] };
      // A push's own notes come back on the next pull, which is in the same sync
      serve((_, index) => (index === 0
        ? { notes: pushes.flatMap(push => push.notes) as SyncNote[], versions: [version] as never }
        : {}), accept);

      expect((await syncService.syncNow()).success).toBe(true);

      expect(deletion.ran()).toBe(true);
      expect(pushes[0].notes.map(n => n.id)).toEqual([id]);
      expect(await noteRepository.getById(id)).toBeNull();
      expect((await noteRepository.getPendingDeletions()).map(d => d.id)).toEqual([id]);

      pushes = [];
      await syncService.syncNow();

      expect(pushes.flatMap(push => push.deletions ?? []).map(d => d.id)).toEqual([id]);
      expect(await noteRepository.getPendingDeletions()).toEqual([]);
      expect(await noteRepository.getById(id)).toBeNull();
      // What came of its history before the server knew went with it
      expect(await versionRepository.getVersionsForNote(id)).toEqual([]);
    });

    /** Deleted here for good, and a version of another device's comes before the server has heard of that */
    async function deletedBeforeAVersionCame(): Promise<Note> {
      const { id } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      const note = await stored(id);
      beforeTheSyncWrites(() => noteService.permanentlyDeleteNote(id));
      const pulled = await remoteNote(1, { id });
      const version = { noteId: id, version: 7, content: await encrypted('from elsewhere'), tags: [], createdAt: NOW, syncedAt: NOW, reason: 'manual-sync', attachments: [] };
      serve(() => ({ notes: [pulled], versions: [version] as never }), accept);
      await syncService.syncNow();
      expect(await noteRepository.getById(id)).toBeNull();
      return note;
    }

    it('a note that is made again before its deletion went has the versions that came meanwhile', async () => {
      const note = await deletedBeforeAVersionCame();
      await noteRepository.create({ ...note, needsSync: true });
      serve(() => ({}), accept);
      await syncService.syncNow();
      expect((await versionRepository.getVersionsForNote(note.id)).map(({ version }) => version)).toContain(7);
    });

    it('so has one whose deletion the server refuses, as it was changed elsewhere', async () => {
      const { id } = await deletedBeforeAVersionCame();
      serve(() => ({}), body => ({ ...accept(body), rejectedDeletions: body.deletions?.map(deletion => deletion.id) }));
      await syncService.syncNow();
      expect((await versionRepository.getVersionsForNote(id)).map(({ version }) => version)).toEqual([7]);
    });

    it('a note permanently deleted during a pull does not come back', async () => {
      const { id } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      const deletion = beforeTheSyncWrites(() => noteService.permanentlyDeleteNote(id));
      const pulled = await remoteNote(1, { id });
      serve(() => ({ notes: [pulled] }), accept);

      expect((await syncService.syncNow()).success).toBe(true);

      expect(deletion.ran()).toBe(true);
      expect(await noteRepository.getById(id)).toBeNull();
      expect((await noteRepository.getPendingDeletions()).map(d => d.id)).toEqual([id]);
    });

    it('a long run of saves after a change made mid-push still names the hash the server took', async () => {
      const { id, old } = await noteShowingAttachment({ needsSync: true });
      const swap = swapBeforeTheSyncWrites(id, old);
      serve(() => ({}), accept);
      await syncService.syncNow();
      expect(swap.newId).toBeDefined();
      const onServer = pushes[0].notes[0].contentHash as string;

      for (let n = 0; n < 60; n++) {
        await noteService.updateNote(id, { content: `edit ${n}` });
      }
      pushes = [];
      await syncService.syncNow();

      // The server's rule: its hash is the pushed parent, the pushed hash, or in the chain
      const [pushed] = pushes[0].notes;
      expect([pushed.parentHash, pushed.contentHash, ...(pushed.hashChain ?? [])]).toContain(onServer);
    });

    it('a note binned during a pull takes the pulled text and stays in the bin', async () => {
      const { id } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW });
      const { contentHash } = await stored(id);
      beforeTheSyncWrites(() => noteRepository.softDelete(id));
      const pulled = await remoteNote(1, { id, parentHash: contentHash, hashChain: [HASH('b'), contentHash] });
      serve(() => ({ notes: [pulled] }), accept);

      await syncService.syncNow();

      const note = await stored(id);
      expect(note).toMatchObject({ deleted: true, needsSync: true, contentHash: HASH('b') });
      expect(note.deletedAt).toBeTruthy();
      expect(await textOf(note)).toBe('remote 1');

      serve(() => ({}), accept);
      await syncService.syncNow();

      expect(pushes[0].notes[0]).toMatchObject({ id, deleted: true, deletedAt: note.deletedAt, contentHash: HASH('b') });
    });

    it('a note restored from the bin during a pull stays restored', async () => {
      const { id } = await noteShowingAttachment({ needsSync: false, syncedAt: NOW, deleted: true, deletedAt: NOW });
      const { contentHash } = await stored(id);
      beforeTheSyncWrites(() => noteRepository.restore(id));
      const pulled = await remoteNote(1, { id, deleted: true, deletedAt: NOW, parentHash: contentHash, hashChain: [HASH('b'), contentHash] });
      serve(() => ({ notes: [pulled] }));

      await syncService.syncNow();

      expect(await stored(id)).toMatchObject({ deleted: false, needsSync: true, contentHash: HASH('b') });
    });

    describe('a conflict over a note permanently deleted meanwhile', () => {
      const refusal = async (id: string) => ({
        id, reason: 'conflict', serverContent: await encrypted('theirs'), serverTags: [], serverModifiedAt: LATER, serverVersion: 2,
        serverAttachments: [], serverPinned: false, serverContentHash: HASH('b'), serverHashChain: [HASH('b')],
      });

      it.each(['push', 'pull'])('is not kept or announced after a %s', async kind => {
        const { id } = await noteShowingAttachment({ needsSync: true, syncedAt: NOW });
        const info = vi.spyOn(toast, 'info');
        const refused = await refusal(id);
        const pulled = await remoteNote(1, { id });
        const record = syncRepository.updateNoteSyncMetadata.bind(syncRepository);
        const spy = vi.spyOn(syncRepository, 'updateNoteSyncMetadata').mockImplementation(async (noteId, state) => {
          if (state.lastSyncStatus === 'conflict') await noteService.permanentlyDeleteNote(id);
          return record(noteId, state);
        });
        serve(
          (_, index) => ({ notes: kind === 'pull' && index === 0 ? [pulled] : [] }),
          () => (kind === 'push' ? { rejected: [refused] as never } : {}),
        );

        await syncService.syncNow();
        spy.mockRestore();
        await syncService.syncNow();

        expect(await noteRepository.getById(id)).toBeNull();
        expect(await syncRepository.getConflictCount()).toBe(0);
        expect(info).not.toHaveBeenCalled();
      });

      it('goes with the note if it is recorded while the note is being deleted', async () => {
        const { id } = await noteShowingAttachment();
        const remove = noteRepository.permanentDelete.bind(noteRepository);
        vi.spyOn(noteRepository, 'permanentDelete').mockImplementation(async noteId => {
          await syncRepository.updateNoteSyncMetadata(id, { lastSyncStatus: 'conflict' });
          return remove(noteId);
        });

        await noteService.permanentlyDeleteNote(id);

        expect(await syncRepository.getConflictCount()).toBe(0);
      });
    });
  });
});
