/**
 * What an import with "replace" leaves in the history of a note when another device or a conflict
 * comes in between: two devices, each with a vault of its own, in an account of today's sync and
 * in a sealed one.
 */
import { IDBFactory } from 'fake-indexeddb';
import { addMessages, locale } from 'svelte-i18n';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FakeSealedServer } from '../../test/fakeSealedServer';
import type { TestAccount } from '../../test/sealedAcceptance';
import { ID, SYNC_KEY } from '../../test/sealedVault';
import { settings } from '../stores/appStore';
import { DEFAULT_SETTINGS } from '../types';
import type { ExportData, SyncNote, SyncNoteVersion, SyncPushRequest } from '../types';
import { getConflicts, resolveKeepBoth, resolveKeepMine, resolveKeepServer } from './conflictService';
import { cryptoService } from './crypto';
import { closeDB, initDB } from './db';
import { importNotes } from './exportService';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { syncSealed } from './sealedSync';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { versionRepository } from './versionRepository';
import { joinAtOnce } from '../../test/joinAtOnce';

const NOTE = ID(1);
const START = Date.parse('2026-12-01T10:00:00.000Z');

/** Today's server as far as it matters here: which push it takes, and that a version's key is its first one's for good */
class FakeServer {
  readonly endpoint = 'https://sync.example.com';
  readonly notes = new Map<string, SyncNote>();
  readonly versions = new Map<string, SyncNoteVersion>();
  /** The keys of versions that were left out, as another has them */
  readonly leftOut: string[] = [];

  fetch = async (url: string | URL | Request, init: RequestInit = {}): Promise<Response> => {
    const at = new Date().toISOString();
    if (String(url).endsWith('/push')) return Response.json(this.push(JSON.parse(await new Response(init.body).text()), at));
    if (String(url).endsWith('/pull')) {
      return Response.json({ notes: [...this.notes.values()], versions: [...this.versions.values()], attachments: [], deletions: [], syncedAt: at, serverTime: at });
    }
    return Response.json({ serverTime: at, version: '1', pendingNotes: 0, totalNotes: 0 });
  };

  private push({ notes, versions }: SyncPushRequest, syncedAt: string) {
    const accepted = notes.filter(note => this.takes(note));
    const rejected = notes.filter(note => !accepted.includes(note)).map(({ id }) => {
      const held = this.notes.get(id)!;
      return {
        id, reason: 'conflict', serverModifiedAt: held.modifiedAt, serverContent: held.content, serverTags: held.tags, serverVersion: 1,
        serverAttachments: held.attachments, serverPinned: held.pinned, serverContentHash: held.contentHash, serverParentHash: held.parentHash,
        serverHashChain: held.hashChain,
      };
    });
    for (const note of accepted) this.notes.set(note.id, note);
    for (const version of versions.filter(({ noteId }) => accepted.some(({ id }) => id === noteId))) {
      const held = this.versions.get(version.versionKey);
      if (!held) this.versions.set(version.versionKey, version);
      else if (held.content !== version.content) this.leftOut.push(version.versionKey);
    }
    return { accepted: accepted.map(({ id }) => ({ id, serverVersion: 1, syncedAt })), rejected };
  }

  private takes({ id, contentHash, parentHash, hashChain, modifiedAt }: SyncNote): boolean {
    const held = this.notes.get(id);
    if (!held) return true;
    const [time, heldTime] = [Date.parse(modifiedAt), Date.parse(held.modifiedAt)];
    if (!contentHash || !held.contentHash) return time >= heldTime;
    if (contentHash === held.contentHash) return !!parentHash || time >= heldTime;
    if ([parentHash, ...(hashChain ?? [])].includes(held.contentHash)) return true;
    return !parentHash && time === heldTime && ![held.parentHash, ...(held.hashChain ?? [])].includes(contentHash);
  }
}

type Name = 'here' | 'there';

describe.each([
  ['not joined', false],
  ['joined', true],
])('an import that replaces a note, %s', (_name, isJoined) => {
  let today: FakeServer;
  let accounts: Record<Name, TestAccount>;
  let vaults: Record<Name, IDBFactory>;
  let key: CryptoKey;
  let current: Name;

  beforeEach(async () => {
    for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
    vi.useFakeTimers({ toFake: ['Date'], now: START });
    key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
    addMessages('en-GB', {});
    await locale.set('en-GB');
    settings.set({ ...DEFAULT_SETTINGS, syncEnabled: true });
    today = new FakeServer();
    const sealed = new FakeSealedServer();
    const here = sealed.account();
    accounts = { here, there: sealed.account(here) };
    vi.stubGlobal('fetch', isJoined ? sealed.fetch : today.fetch);
    vaults = { here: new IDBFactory(), there: new IDBFactory() };
    for (const name of ['there', 'here'] as const) {
      await use(name);
      const { endpoint, apiKey, generation, keyId } = accounts[name];
      await syncRepository.updateMetadata({
        syncEnabled: true, syncEndpoint: isJoined ? endpoint : today.endpoint, userId: ID(900), clientId: ID(name === 'here' ? 901 : 902),
        apiKey: JSON.stringify(await cryptoService.encryptText(apiKey, key)),
      });
      if (isJoined) await joinAtOnce(SYNC_KEY, generation, keyId);
    }
  });

  afterEach(() => {
    closeDB();
    keyManager.clearMasterKey();
    settings.set(DEFAULT_SETTINGS);
    vi.unstubAllGlobals();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  const later = () => vi.setSystemTime(Date.now() + 1000);
  async function use(name: Name) {
    current = name;
    closeDB();
    globalThis.indexedDB = vaults[name];
    keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    await initDB();
  }
  async function sync(...names: Name[]) {
    for (const name of names) {
      await use(name);
      later();
      if (isJoined) {
        const { stopped, error } = await syncSealed(accounts[name]);
        if (stopped) throw error ?? new Error(stopped);
      } else {
        const { success, error } = await syncService.syncNow();
        if (!success) throw new Error(error);
      }
    }
  }
  /** As the editor does it: an autosave on the way, then another, and closing */
  async function type(text: string) {
    for (const content of [`${text}, typing`, text]) {
      later();
      await noteService.updateNote(NOTE, { content });
    }
    await noteService.keepClosingVersion(NOTE);
  }
  /** A file that was exported now, or before the note was made */
  async function bring(content = 'imported', isOld = false) {
    later();
    const modifiedAt = isOld ? '2026-01-01T10:00:00.000Z' : new Date().toISOString();
    const result = await importNotes({
      version: '1.0', exportDate: modifiedAt, notes: [{ id: NOTE, createdAt: modifiedAt, modifiedAt, content, tags: [], attachments: [], pinned: false }],
    } as unknown as ExportData, 'replace');
    expect(result.errors).toEqual([]);
  }
  /** Today's import starts the note's hashes anew, so that server can't tell what it replaces and asks */
  async function syncImport(...others: Name[]) {
    await sync('here');
    expect(await getConflicts()).toHaveLength(isJoined ? 0 : 1);
    if (!isJoined) {
      later();
      await resolveKeepMine(NOTE);
      await sync('here');
    }
    await sync(...others);
  }
  /** A note that both have, edited before or as it was made */
  async function made(isEdited: boolean) {
    await noteService.createNote('made', [], { id: NOTE });
    if (isEdited) await type('edited');
    await sync('here', 'there', 'here');
  }
  const plain = ({ content }: { content: string }) => cryptoService.decryptText(JSON.parse(content), key);
  const history = async (name: Name = current) => {
    await use(name);
    return Promise.all((await versionRepository.getVersionsForNote(NOTE)).map(plain));
  };
  const text = async () => (await noteService.getNote(NOTE))?.content;
  const times = (texts: string[], one: string) => texts.filter(each => each === one).length;

  describe.each([
    ['mine', resolveKeepMine],
    ['the server\'s', resolveKeepServer],
    ['both', resolveKeepBoth],
  ])('with a conflict settled with %s', (choice, settle) => {
    it('that a sync finds after it', async () => {
      await made(true);
      await use('there');
      await type('theirs');
      await sync('there');

      await use('here');
      await bring('imported', true);
      await sync('here');
      expect(await getConflicts()).toHaveLength(1);
      later();
      await settle(NOTE);
      expect(await text()).toBe(choice === 'the server\'s' ? 'theirs' : 'imported');
      await type('typed');
      await sync('here');

      const kept = await history();
      expect(kept).toEqual(expect.arrayContaining(['made', 'edited', 'imported', 'typed']));
      expect([times(kept, 'imported'), times(kept, 'typed')]).toEqual([1, 1]);
      expect(today.leftOut).toEqual([]);
    });

    it('that waited before it', async () => {
      await made(false);
      await use('there');
      await type('theirs');
      await use('here');
      await type('mine');
      await sync('there', 'here');
      expect(await getConflicts()).toHaveLength(1);

      await bring();
      later();
      await settle(NOTE);
      await type('typed');

      const kept = await history();
      expect(kept).toEqual(expect.arrayContaining(['made', 'mine', 'imported', 'typed']));
      expect([times(kept, 'imported'), times(kept, 'typed')]).toEqual([1, 1]);
    });
  });

  it('with a conflict over an old file alone', async () => {
    await made(true);
    await bring('imported', true);
    await sync('here');
    expect(await getConflicts()).toHaveLength(isJoined ? 0 : 1);
    if (!isJoined) await resolveKeepMine(NOTE);
    await type('typed');
    expect(await history()).toEqual(expect.arrayContaining(['made', 'edited', 'imported', 'typed']));
  });

  describe.each([
    ['made', false],
    ['edited', true],
  ])('over one that was only %s', (_state, isEdited) => {
    // Today's sync has no way to give a version to others whose number may be another's
    const isSent = isJoined || !isEdited;

    it('and another device types over first', async () => {
      await made(isEdited);
      await bring();
      await syncImport('there');
      await type('theirs');
      await sync('there', 'here');
      await type('typed');
      await sync('here', 'there');

      const [here, there] = [await history('here'), await history('there')];
      expect(here).toEqual(expect.arrayContaining(['made', 'imported', 'theirs', 'typed']));
      expect(times(here, 'imported')).toBe(1);
      if (isSent) expect(times(there, 'imported')).toBe(1);
      expect(today.leftOut).toEqual([]);
    });

    it('and another device pins', async () => {
      await made(isEdited);
      await bring();
      await syncImport('there');
      await noteService.togglePin(NOTE);
      await sync('there', 'here');
      await type('typed');
      await sync('here', 'there');

      const [here, there] = [await history('here'), await history('there')];
      expect(here).toEqual(expect.arrayContaining(['made', 'imported', 'typed']));
      expect(times(here, 'imported')).toBe(1);
      if (isSent) expect(times(there, 'imported')).toBe(1);
    });

    it('and that is typed over here first', async () => {
      await made(isEdited);
      await bring();
      await syncImport('there', 'here');
      await type('typed');
      await sync('here', 'there');

      const replaced = isEdited ? ['edited', 'made'] : ['made'];
      // Keeping the import over the server's side puts that side into the history as well
      expect(await history('here')).toEqual(['typed', ...(isJoined ? [] : [replaced[0]]), 'imported', ...replaced]);
      if (isSent) expect(await history('there')).toEqual(expect.arrayContaining(['imported', 'typed']));
    });
  });

  it('takes no version\'s place that another device has made meanwhile', async () => {
    await made(true);
    await use('there');
    await type('theirs');
    await sync('there');

    await use('here');
    await bring();
    await sync('here');
    if ((await getConflicts()).length) await resolveKeepMine(NOTE);
    await type('typed');
    await sync('here', 'there', 'here');

    expect(today.leftOut).toEqual([]);
    expect(await history('here')).toEqual(expect.arrayContaining(['made', 'edited', 'theirs', 'imported', 'typed']));
    expect(await history('there')).toEqual(expect.arrayContaining(['made', 'edited', 'theirs', 'typed']));
  });

  it('takes no version\'s place either when a second file comes over a note that was never edited', async () => {
    await made(false);
    await bring('first');
    await bring('second');
    await use('there');
    await type('theirs');
    await syncImport('there');
    expect(await getConflicts()).toHaveLength(1);
    later();
    await resolveKeepMine(NOTE);
    await sync('there', 'here');
    expect(await text()).toBe('theirs');
    await type('typed');
    await sync('here', 'there', 'here');

    expect(today.leftOut).toEqual([]);
    expect(await history('here')).toEqual(expect.arrayContaining(['made', 'first', 'second', 'theirs', 'typed']));
    expect(await history('there')).toEqual(expect.arrayContaining(['made', 'first', 'theirs', 'typed']));
  });

  it('never makes a version another, whatever is imported in turn', async () => {
    await made(false);
    const seen = new Map<string, string>();
    for (const file of ['one', 'two', 'one', 'two', 'two', 'one']) {
      await bring(file);
      await sync('here', 'there', 'here');
      for (const { versionKey, content } of await versionRepository.getVersionsForNote(NOTE)) {
        expect(seen.get(versionKey) ?? content).toBe(content);
        seen.set(versionKey, content);
      }
    }
    expect((await history()).sort()).toEqual(['made', 'one', 'two']);
    expect((await noteRepository.getById(NOTE))?.version).toBeGreaterThan(0);
  });
});
