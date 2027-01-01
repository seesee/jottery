/**
 * Moving an account to a new sealed copy: one of version 1, and a sealed one that gets another key.
 * What the server has in the end is opened and held against what it had, worked out apart from the
 * move. sealedMove.stops.test.ts stops it everywhere, and sealedMove.hostile.test.ts has servers
 * that aren't honest.
 */
import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FakeRequest } from '../../test/fakeSealedServer';
import {
  agreeing, bytesOf, expectedOf, oldBlob, oldNote, oldVersion, oldWorld, openAccount, plantBad, plantMuch, plantOld, quickPasswords, rowsLeft, sealedWorld, shownBy, wrappedOld, type OldWorld, type Shown,
} from '../../test/movingVault';
import { setPassword, USER, wrappedFor } from '../../test/oldVault';
import { OTHER_PASSWORD, PASSWORD, SYNC_KEY, THIRD_PASSWORD } from '../../test/secrets';
import { closeVault, encrypt, ID, noteBody, sealed, sealedDeletion, searchBody, token, type JoinedVault } from '../../test/sealedVault';
import { settings } from '../stores/appStore';
import { attachmentRepository } from './attachmentRepository';
import { cryptoService } from './crypto';
import { getDB, STORES, writeTogether } from './db';
import { changePassword, ensureServerWrappedKey } from './initService';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { openItem, sealBlob } from './sealedFormat';
import { join } from './sealedJoin';
import { giveUpMove, runMove, type MoveOptions, type MoveOutcome, type MoveProgress } from './sealedMove';
import { discardMove, nameRows, settleRows, storeRows } from './sealedMoveRecord';
import { syncSealed } from './sealedSync';
import * as sealedVault from './sealedVault';
import { checkServerPassword, keepCommitText, ownConnection, type CommitText } from './sealedVault';
import { alone } from './syncLock';
import { moveItemKey, putMoveIn, syncRepository } from './syncRepository';
import { envelopeOpenedBy } from './vaultPassword';

let waits: number[];
let now: number;
beforeEach(() => { quickPasswords(); waits = []; now = 0; });
afterEach(async () => { await closeVault(); vi.restoreAllMocks(); });

const pace = { now: () => now, wait: async (ms: number) => { waits.push(ms); } };
/** What ends a move without a name for it is a fault */
const run = async (purpose: MoveOptions['purpose'], over: Partial<MoveOptions>) => {
  const outcome = await runMove({ purpose, password: PASSWORD, pace, sync: async () => {}, ...over });
  if ('error' in outcome) throw outcome.error;
  return outcome;
};
const upgrade = (over: Partial<MoveOptions> = {}) => run('upgrade', over);
const replaceKey = (over: Partial<MoveOptions> = {}) => run('replaceKey', over);

const MOVE = '/api/v2/vault/next';
const isStart = ({ method, path }: FakeRequest) => method === 'POST' && path === MOVE;
const isItems = ({ path }: FakeRequest) => path === `${MOVE}/items`;
const isFile = ({ path }: FakeRequest) => path.startsWith(`${MOVE}/blobs/`);
const isCommit = ({ path }: FakeRequest) => path === `${MOVE}/commit`;
const isEnd = ({ method }: FakeRequest) => method === 'DELETE';
const isList = ({ method, path }: FakeRequest) => method === 'GET' && path === MOVE;
const count = ({ server }: Pick<JoinedVault, 'server'>, is: (request: FakeRequest) => boolean) => server.requests.filter(is).length;
const answer = (status: number, code?: string, more: object = {}) => new Response(JSON.stringify({ error: 'no', ...(code && { code }), ...more }), { status });
const itemsIn = ({ body }: FakeRequest) => (body as { items: { kind: string; id: string; ancestors: string[] }[] }).items;

/** Do something once, before or after a request */
const onceBefore = ({ server }: Pick<JoinedVault, 'server'>, is: (request: FakeRequest) => boolean, act: () => unknown) => {
  server.before = async request => {
    if (!is(request)) return undefined;
    server.before = undefined;
    return await act() as Response | undefined;
  };
};

/** The commit goes through, and this device doesn't hear of it */
const loseReply = async ({ server }: Pick<JoinedVault, 'server'>, go: () => Promise<MoveOutcome>) => {
  server.after = async (request, response) => {
    if (!isCommit(request) || !response.ok) return undefined;
    server.before = async () => { throw new TypeError('offline'); };
    return answer(500);
  };
  expect(await go()).toMatchObject({ state: 'stopped', reason: 'offline' });
  server.before = server.after = undefined;
  server.requests = [];
};

const done = { state: 'done', join: { state: 'joined' } };
const expectMoved = async (world: OldWorld, password = PASSWORD) => {
  const moved = await openAccount(world.server, world.account, password);
  const expected = await expectedOf(world.old, moved.keys);
  expect([...moved.items].sort()).toEqual([...expected.items].sort());
  expect(moved.files).toEqual(expected.files);
  return moved;
};
const names = (shown: Shown[]) => shown.map(({ name }) => name).sort();

describe('an account of version 1', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); });

  it('is moved whole, and this device is in it', async () => {
    await plantMuch(world);
    expect(await upgrade()).toMatchObject({ ...done, leftBehind: 0 });
    const moved = await expectMoved(world);
    expect([moved.items.size, [...moved.files]]).toEqual([11, [[ID(40), 'file 40'], [ID(41), 'file 41'], [ID(42), 'file 42'], [ID(44), 'file 44']]]);
    expect(moved.items.get(`note ${ID(1)}`)).toMatchObject({ body: { content: '\uFEFF# Title\nbody', tags: ['Work', 'home'] }, blobs: [ID(40)] });
    expect(world.old.isSealed).toBe(true);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ generation: 1, keyId: moved.keys.keyId });
    expect(await rowsLeft()).toBe(0);
    expect((await noteService.getNote(ID(1)))?.content).toBe('# Title\nbody'); // as `decryptText` shows every note
    // What is asked of version 1 is asked as by a client that knows version 2
    const old = world.server.requests.filter(({ path }) => path.startsWith('/api/v1/'));
    expect(old.length).toBeGreaterThan(5);
    expect(old.every(({ format }) => format === '2')).toBe(true);
  });

  it('with nothing in it is moved too', async () => {
    expect(await upgrade()).toMatchObject(done);
    expect((await expectMoved(world)).items.size).toBe(0);
  });

  it('goes in as many pages as it has', async () => {
    await plantOld(world, { notes: await Promise.all(Array.from({ length: 230 }, (_, n) => oldNote(n + 100))) });
    const told: MoveProgress[] = [];
    expect(await upgrade({ onProgress: progress => { told.push(progress); now += 100; } })).toMatchObject(done);
    expect((await expectMoved(world)).items.size).toBe(230);
    expect(told.at(-1)).toMatchObject({ read: 230, sent: 230, files: 0 });
  }, 30_000);

  it('syncs this device first, and moves all the same if that fails', async () => {
    const order: string[] = [];
    world.server.after = async ({ method, path }) => { order.push(`${method} ${path}`); return undefined; };
    expect(await upgrade({ sync: async () => { order.push('sync'); throw new Error('no'); } })).toMatchObject(done);
    expect(order.indexOf('sync')).toBeGreaterThan(-1);
    expect(order.indexOf('sync')).toBeLessThan(order.indexOf(`POST ${MOVE}`));
  });

  describe('is only moved by who can read it', () => {
    beforeEach(async () => { await plantMuch(world); });
    const nothingSent = async (outcome: Promise<MoveOutcome>, expected: object) => {
      expect(await outcome).toEqual(expected);
      expect(world.server.requests.filter(({ method, path }) => method !== 'GET' && path !== '/api/v1/sync/pull')).toEqual([]);
      expect(await rowsLeft()).toBe(0);
    };

    it('not with a password that opens nothing', () => nothingSent(upgrade({ password: THIRD_PASSWORD }), { state: 'wrongPassword' }));

    it('not with this vault\'s, if another device has changed the account\'s', async () => {
      world.old.putKey(await wrappedOld(OTHER_PASSWORD));
      await nothingSent(upgrade(), { state: 'needsPassword' });
    });

    it('but with the account\'s, which this vault\'s then differs from', async () => {
      world.old.putKey(await wrappedOld(OTHER_PASSWORD));
      expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
      await expectMoved(world, OTHER_PASSWORD);
      expect(await syncRepository.getSealedDevice()).toMatchObject({ passwordChangedElsewhere: true });
    });

    describe('after a change of this vault\'s password that the server hasn\'t had yet', () => {
      const isPut = ({ method, path }: FakeRequest) => method === 'PUT' && path === '/api/v1/auth/wrapped-key';
      /** The account is still under the one before, which may have leaked */
      beforeEach(async () => {
        world.old.putKey(await wrappedOld(OTHER_PASSWORD));
        await syncRepository.updateMetadata({ serverKeyStale: true });
      });

      it.each<[string, (() => Response) | undefined]>([
        ['at once', undefined],
        ['though the server fails first', () => answer(500)],
        ['though another device writes the key at that moment', () => answer(409)],
      ])('finishes that, so the account doesn\'t stay under the old one for good: %s', async (_how, first) => {
        if (first) onceBefore(world, isPut, first);
        expect(await upgrade()).toMatchObject(done);
        await expectMoved(world);
        expect((await syncRepository.getSealedDevice())?.passwordChangedElsewhere).toBeUndefined();
        expect(await checkServerPassword(PASSWORD)).toBe('inStep');
      });

      describe('and that it doesn\'t take', () => {
        /** As it happens: the password is changed while the server is out of reach. What it was may have leaked */
        beforeEach(async () => {
          world.old.putKey(await wrappedOld(PASSWORD));
          await syncRepository.updateMetadata({ serverKeyStale: false });
          await ensureServerWrappedKey(PASSWORD);
          world.server.before = async () => { throw new TypeError('offline'); };
          await changePassword(PASSWORD, OTHER_PASSWORD);
          world.server.before = undefined;
        });
        const refusing = (status: number) => { world.server.before = async request => isPut(request) ? answer(status) : undefined; };

        it.each([426, 400, 500])('with %i: the account is moved under the new one all the same', async status => {
          refusing(status);
          expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject(done);
          await expectMoved(world, OTHER_PASSWORD);
          expect((await syncRepository.getSealedDevice())?.passwordChangedElsewhere).toBeUndefined();
        });

        it.each([426, undefined])('the one that was given up isn\'t taken for it (%s)', async status => {
          if (status) refusing(status);
          expect(await upgrade({ password: PASSWORD })).toEqual({ state: 'wrongPassword' });
          expect(count(world, isStart)).toBe(0);
          expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject(done);
          await expectMoved(world, OTHER_PASSWORD);
        });

        it('one that another device has given the account since stays the account\'s', async () => {
          world.old.putKey(await wrappedOld(THIRD_PASSWORD));
          refusing(426);
          expect(await upgrade({ password: OTHER_PASSWORD })).toEqual({ state: 'needsPassword' });
          expect(await upgrade({ password: THIRD_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
          await expectMoved(world, THIRD_PASSWORD);
        });

        it('with a key that isn\'t the account\'s, nothing is moved', async () => {
          refusing(426);
          const other = await crypto.subtle.importKey('raw', new Uint8Array(32).fill(9), 'AES-GCM', true, ['encrypt', 'decrypt']);
          const text = JSON.stringify(await cryptoService.encryptText('another\'s', other));
          for (const note of world.old.notes.values()) note.content = text;
          for (const version of world.old.versions.values()) version.content = text;
          for (const search of world.old.searches.values()) search.name = text;
          expect(await upgrade({ password: OTHER_PASSWORD })).toEqual({ state: 'stopped', reason: 'foreignKey' });
          expect(count(world, isStart)).toBe(0);
        });
      });
    });

    it('without a key of the account by whoever has synced it', async () => {
      world.old.wrappedKey = null;
      await nothingSent(upgrade({ password: OTHER_PASSWORD }), { state: 'wrongPassword' });
      expect(await upgrade()).toMatchObject(done);
      await expectMoved(world);
      expect(world.server.requests.find(isCommit)!.body).toMatchObject({ keyUpdatedAt: null });
    });

    it('without one, not by a device that never has', async () => {
      world.old.wrappedKey = null;
      await syncRepository.updateMetadata({ lastSyncAt: undefined });
      await nothingSent(upgrade(), { state: 'stopped', reason: 'noKey' });
    });

    it('not with this vault\'s key, if the account has none and that opens nothing of it', async () => {
      world.old.wrappedKey = null;
      const other = await crypto.subtle.importKey('raw', new Uint8Array(32).fill(9), 'AES-GCM', true, ['encrypt', 'decrypt']);
      const text = JSON.stringify(await cryptoService.encryptText('another\'s', other));
      for (const note of world.old.notes.values()) note.content = text;
      for (const version of world.old.versions.values()) version.content = text;
      for (const search of world.old.searches.values()) search.name = text;
      await nothingSent(upgrade(), { state: 'stopped', reason: 'foreignKey' });
    });

    it('not with a key that is wrapped in a way that isn\'t known', async () => {
      world.old.putKey({ ...await wrappedOld(PASSWORD), kdfVersion: 2 });
      await nothingSent(upgrade(), { state: 'stopped', reason: 'unreadableKey' });
    });

    it('not if the connection doesn\'t say whose it is', async () => {
      await syncRepository.updateMetadata({ userId: undefined });
      await nothingSent(upgrade(), { state: 'stopped', reason: 'unknownUser' });
    });

    it('with what either key opens, if this vault has another than the account says', async () => {
      const key = new Uint8Array(32).fill(9);
      world.old.putKey(await wrappedOld(OTHER_PASSWORD, key));
      const other = await crypto.subtle.importKey('raw', key, 'AES-GCM', true, ['encrypt', 'decrypt']);
      await plantOld(world, { notes: [await oldNote(8, { content: JSON.stringify(await cryptoService.encryptText('under the other', other)) })] });
      expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject({ ...done, leftBehind: 0 });
      const { items } = await openAccount(world.server, world.account, OTHER_PASSWORD);
      expect(items.get(`note ${ID(8)}`)?.body).toMatchObject({ content: 'under the other' });
      expect(items.size).toBe(12);
    });
  });

  describe('that has things which can\'t be converted', () => {
    beforeEach(async () => { await plantMuch(world); await plantBad(world); });
    /** Everything that is asked about. The file that no note names is only found missing as the move is committed */
    const allShown = async () => shownBy(await upgrade({ agreed: shownBy(await upgrade()) }));

    it('is left alone until the person has seen exactly those', async () => {
      const first = await upgrade();
      expect(first).toMatchObject({ state: 'needsAgreement' });
      const items = first.state === 'needsAgreement' ? [...first.items].sort((a, b) => a.name < b.name ? -1 : 1) : [];
      expect(items).toEqual([
        { name: `note:${ID(60)}`, kind: 'note', id: ID(60), reason: 'unreadable', field: 'content', date: expect.any(String), isHeldHere: false },
        { name: `note:${ID(61)}`, kind: 'note', id: ID(61), reason: 'badDate', field: 'modifiedAt', title: 'undated', isHeldHere: false },
        { name: 'note:my-note', kind: 'note', id: 'my-note', reason: 'badId', field: 'id', title: 'Kept', date: expect.any(String), isHeldHere: false, canCopy: true },
        { name: 'version:my-note:1', kind: 'version', id: 'my-note:1', reason: 'badId', field: 'noteId', title: 'text my-note at 1', date: expect.any(String), noteId: 'my-note', isHeldHere: false },
      ].map(item => ({ ...item, entry: expect.any(String) })));
      expect(count(world, isCommit)).toBe(0);
      // A title is the person's own text
      const rows = JSON.stringify(await getDB().getAll(STORES.SEALED_MOVE));
      for (const text of ['Kept', 'undated', 'Title']) expect(rows).not.toContain(text);

      const shown = shownBy(first);
      expect(await upgrade({ agreed: shown.slice(1) })).toMatchObject({ state: 'needsAgreement' });
      // A file that no note names shows only as the server compares the two
      const second = await upgrade({ agreed: shown });
      expect(names(shownBy(second))).toEqual([...names(shown), `file:${ID(62)}`].sort());
      expect(world.server.vaultOf(world.account).state).toBe('legacy');

      expect(await upgrade({ agreed: shownBy(second) })).toMatchObject({ ...done, leftBehind: 5 });
      const sent = world.server.requests.filter(isCommit).at(-1)!.body as { leftBehind: { items: unknown[]; blobs: string[] } };
      expect([sent.leftBehind.items.length, sent.leftBehind.blobs]).toEqual([4, [ID(62)]]);
      const { items: moved, files } = await openAccount(world.server, world.account);
      expect([...moved.keys()].filter(name => !name.includes('my-note'))).toHaveLength(12); // the version of the note that doesn't open too
      expect(moved.has(`version ${ID(60)}:1`)).toBe(true);
      expect(files.get('my-file')).toBe('mine');
    });

    it.each<[string, string, (world: OldWorld) => Promise<unknown>]>([
      ['note', `note:${ID(61)}`, async old => plantOld(old, { notes: [await oldNote(61, { createdAt: 'then', modifiedAt: 'some day', text: 'hours of work' })] })],
      ['version', 'version:my-note:1', async old => plantOld(old, { versions: [await oldVersion('my-note', 1, { text: 'another' })] })],
      ['file', `file:${ID(62)}`, async old => old.old.blobs.set(ID(62), btoa('another'))],
    ])('asks again about a %s that has changed since, before the move or as it is committed', async (_kind, name, change) => {
      const agreed = await allShown();
      await change(world);
      const second = shownBy(await upgrade({ agreed }));
      expect(names(second)).toEqual(names(agreed));
      expect(second.filter(({ entry }, index) => entry !== agreed[index].entry).map(each => each.name)).toEqual([name]);
      if (name.startsWith('file')) return; // the server of version 1 never has another under the same name
      let isChanged = false;
      world.server.before = async request => {
        if (isCommit(request) && !isChanged) { isChanged = true; await change(world); }
        return undefined;
      };
      expect(names(shownBy(await upgrade({ agreed: second })))).toEqual(names(agreed));
      expect(world.server.vaultOf(world.account).state).toBe('legacy');
    });

    it('asks again if there are more by then', async () => {
      const agreed = shownBy(await upgrade());
      await plantOld(world, { notes: [await oldNote('another')] });
      expect(names(shownBy(await upgrade({ agreed })))).toEqual([...names(agreed), 'note:another'].sort());
      expect(count(world, isCommit)).toBe(0);
    });

    it('says what this device has a good one of, which then goes up', async () => {
      const held = await noteService.createNote('good here', []);
      await plantOld(world, { notes: [await oldNote(0, { id: held.id, content: '{}' })] });
      const first = await upgrade();
      expect(first.state === 'needsAgreement' && first.items.find(({ id }) => id === held.id)).toMatchObject({ isHeldHere: true, reason: 'unreadable' });
      expect((await agreeing(agreed => upgrade({ agreed }))).outcome).toMatchObject(done);
      expect((await openAccount(world.server, world.account)).items.get(`note ${held.id}`)?.body).toMatchObject({ content: 'good here' });
    });

    it('doesn\'t ask for versions of a note that is deleted by then', async () => {
      const first = await upgrade();
      await plantOld(world, { versions: [await oldVersion(4, 9, { content: '{}' })] });
      expect(names(shownBy(await upgrade()))).toContain(`version:${ID(4)}:9`);
      world.old.notes.delete(ID(4));
      for (const key of [...world.old.versions.keys()]) if (key.startsWith(ID(4))) world.old.versions.delete(key);
      world.old.versions.delete(ID(51));
      await plantOld(world, { gone: [4] });
      expect(shownBy(await upgrade())).toEqual(shownBy(first));
    });

    it('keeps a note as a copy under another id, with its history and files, if the person wants it', async () => {
      const agreed = await allShown();
      expect(await noteRepository.getAll()).toEqual([]);
      const outcome = await upgrade({ agreed, copyNotes: true });
      expect(outcome).toMatchObject({ ...done, copiedNoteIds: [expect.any(String)] });
      const [id] = outcome.copiedNoteIds!;
      const { items, files } = await openAccount(world.server, world.account);
      const { body, blobs } = items.get(`note ${id}`)!;
      const [file] = blobs.filter(each => each !== ID(40));
      expect(blobs.sort()).toEqual([file, ID(40)].sort());
      expect(body).toMatchObject({ content: `# Kept\n![f](attachment:${file}) ![g](attachment:${ID(40)})` });
      expect(files.get(file)).toBe('mine');
      expect(items.get(`version ${id}:1`)?.body).toMatchObject({ content: 'text my-note at 1', noteId: id });
      expect((await noteRepository.getAll()).filter(note => note.id === id)).toHaveLength(1);
    });

    it('makes a copy once, whatever becomes of the move, and never again over what the person did to it', async () => {
      const agreed = await allShown();
      onceBefore(world, isCommit, () => answer(403));
      const first = await upgrade({ agreed, copyNotes: true });
      expect(first).toMatchObject({ state: 'stopped', reason: 'disabled', copiedNoteIds: [expect.any(String)] });
      const [id] = first.copiedNoteIds!;
      expect((await noteRepository.getById(id))!.needsSync).toBe(true); // before this device joins, and whatever the account has then
      await noteService.updateNote(id, { content: 'changed since' });
      expect(await syncRepository.getMove().then(move => giveUpMove(move!.moveId!, { pace }))).toEqual({ state: 'gaveUp' });
      const second = await upgrade({ agreed, copyNotes: true });
      expect(second).toMatchObject(done);
      const all = await noteRepository.getAll();
      expect(all.filter(note => note.id === id)).toHaveLength(1);
      expect((await openAccount(world.server, world.account)).items.get(`note ${id}`)?.body).toMatchObject({ content: 'changed since' });
    });

    it('doesn\'t write over what the person put in a copy of an earlier move, when the note is changed elsewhere before the commit', async () => {
      const agreed = await allShown();
      onceBefore(world, isCommit, () => answer(507, 'storage_quota_exceeded'));
      const [id] = (await upgrade({ agreed, copyNotes: true })).copiedNoteIds!;
      expect(await giveUpMove((await syncRepository.getMove())!.moveId!, { pace })).toEqual({ state: 'gaveUp' });
      await noteService.updateNote(id, { content: 'hours of work' });
      onceBefore(world, isCommit, async () => plantOld(world, { notes: [await oldNote('my-note', { text: '# Kept\nEDITED', contentHash: 'c'.repeat(64) })] }));
      const { outcome } = await agreeing(more => upgrade({ agreed: more, copyNotes: true }));
      expect(outcome).toMatchObject(done);
      const contents = (await noteService.getAllNotes()).map(({ content }) => content);
      expect(contents).toContain('hours of work');
      expect(contents).toContain('# Kept\nEDITED');
    });

    describe('keeps a copy of a note one of whose files only gets to the server later', () => {
      const arrives = async () => { world.old.blobs.set('late-file', await oldBlob(bytesOf('late'))); };
      const inCopy = async () => {
        const { items, files } = await openAccount(world.server, world.account);
        const copy = [...items.values()].find(({ body }) => (body as { content?: string }).content?.startsWith('with a late one'))!;
        return [copy.blobs.length, files.get(copy.blobs[0])];
      };
      beforeEach(async () => {
        await plantOld(world, {
          notes: [await oldNote('late-note', { text: 'with a late one ![f](attachment:late-file)', attachments: [{ id: 'late-file', filename: await encrypt('f.txt'), mimeType: 'text/plain', size: 4, data: 'late-file' }] })],
        });
      });

      it('as it is committed: the copy has it', async () => {
        const agreed = await allShown();
        onceBefore(world, isCommit, arrives);
        expect((await agreeing(more => upgrade({ agreed: [...agreed, ...more], copyNotes: true }))).outcome).toMatchObject(done);
        expect(await inCopy()).toEqual([1, 'late']);
      });

      it('before it is gone on with, for which nobody asks for copies again: the copy has it', async () => {
        const agreed = await allShown();
        onceBefore(world, isCommit, () => answer(507, 'storage_quota_exceeded'));
        expect(await upgrade({ agreed, copyNotes: true })).toMatchObject({ state: 'overQuota' });
        await arrives();
        expect((await agreeing(more => upgrade({ agreed: [...agreed, ...more] }))).outcome).toMatchObject(done);
        expect(await inCopy()).toEqual([1, 'late']);
      });
    });

    it('says how much stayed behind, also if the answer to the commit was lost', async () => {
      const agreed = await allShown();
      await loseReply(world, () => upgrade({ agreed }));
      expect(await upgrade()).toMatchObject({ ...done, leftBehind: agreed.length });
    });

    it('still shows what stays behind by its title after the notes password was changed', async () => {
      const before = shownBy(await upgrade());
      await changePassword(PASSWORD, OTHER_PASSWORD);
      const after = await upgrade({ password: OTHER_PASSWORD });
      expect(shownBy(after)).toEqual(before);
      expect(after.state === 'needsAgreement' && after.items.find(({ name }) => name === 'note:my-note')).toMatchObject({ title: 'Kept' });
    });

    describe('keeps a copy of a note that is then changed elsewhere', () => {
      let first: string;
      const contents = async (id: string) => (await noteService.getNote(id))?.content;
      const historyOf = (items: Map<string, { body: unknown; noteId: string | null }>, id: string) =>
        [...items.values()].filter(({ noteId }) => noteId === id).map(({ body }) => (body as { content: string }).content).sort();
      const edit = async () => plantOld(world, {
        notes: [await oldNote('my-note', { text: '# Kept\nEDITED', contentHash: 'c'.repeat(64) })], versions: [await oldVersion('my-note', 2, { text: 'IN BETWEEN' })],
      });
      const goOn = () => agreeing(agreed => upgrade({ agreed, copyNotes: true }));
      beforeEach(async () => {
        const agreed = await allShown();
        onceBefore(world, isCommit, () => answer(507, 'storage_quota_exceeded'));
        const outcome = await upgrade({ agreed, copyNotes: true });
        expect(outcome.state).toBe('overQuota');
        [first] = outcome.copiedNoteIds!;
      });

      it('which is brought up to date, with the versions since, if nobody has touched it', async () => {
        // A sync of version 1 has given the number of one to another meanwhile
        const [version] = await getDB().getAll(STORES.NOTE_VERSIONS);
        await getDB().put(STORES.NOTE_VERSIONS, { ...version, versionKey: `${first}:2`, contentHash: 'd'.repeat(64), createdAt: '2026-12-02T09:00:00Z' });
        await edit();
        const asked = await upgrade({ copyNotes: true });
        expect(asked.state === 'needsAgreement' && asked.items.find(({ name }) => name === 'note:my-note')).not.toHaveProperty('copiedTo');
        const { outcome } = await goOn();
        expect(outcome).toMatchObject({ ...done, copiedNoteIds: [first] });
        expect((await noteRepository.getAll()).filter(({ id }) => id === first)).toHaveLength(1);
        expect(await contents(first)).toBe('# Kept\nEDITED');
        const { items } = await openAccount(world.server, world.account);
        expect(items.get(`note ${first}`)?.body).toMatchObject({ content: '# Kept\nEDITED' });
        expect(historyOf(items, first)).toEqual(['IN BETWEEN', 'text my-note at 1', 'text my-note at 1']);
      });

      it('beside which the new state is kept as well, if somebody has', async () => {
        await noteService.updateNote(first, { content: 'mine' });
        await edit();
        const { outcome } = await goOn();
        expect(outcome).toMatchObject({ ...done, copiedNoteIds: [expect.any(String)] });
        const [second] = outcome.copiedNoteIds!;
        expect([await contents(first), await contents(second)]).toEqual(['mine', '# Kept\nEDITED']);
        const { items } = await openAccount(world.server, world.account);
        expect(historyOf(items, second)).toEqual(['IN BETWEEN', 'text my-note at 1']);
        expect(historyOf(items, first)).toContain('text my-note at 1');
      });

      it('and deleted for good here: only the new state is there then', async () => {
        await noteService.permanentlyDeleteNote(first);
        await edit();
        const [second] = (await goOn()).outcome.copiedNoteIds!;
        expect([await contents(first), await contents(second)]).toEqual([undefined, '# Kept\nEDITED']);
      });

      it.each<[string, () => Promise<unknown>, string | undefined]>([
        ['typed in', () => noteService.updateNote(first, { content: 'typed just now' }), 'typed just now'],
        ['put in the bin', () => noteService.deleteNote(first), '# Kept'],
        ['deleted for good', () => noteService.permanentlyDeleteNote(first), undefined],
      ])('and is %s between the reading and the storing of it: neither that nor the new state is lost', async (_what, act, left) => {
        world.old.blobs.set(ID(45), await oldBlob(bytesOf('new')));
        await plantOld(world, {
          notes: [await oldNote('my-note', { text: '# Kept\nEDITED', contentHash: 'c'.repeat(64), attachments: [{ id: ID(45), filename: await encrypt('new.txt'), mimeType: 'text/plain', size: 3, data: ID(45) }] })],
        });
        // The file is the last that is made ready before the copy is stored
        const { encryptBinary } = cryptoService;
        vi.spyOn(cryptoService, 'encryptBinary').mockImplementationOnce(async (...args) => {
          await act();
          return encryptBinary.apply(cryptoService, args);
        });
        const { outcome } = await goOn();
        const second = outcome.copiedNoteIds!.find(id => id !== first)!;
        expect((await contents(first))?.split('\n')[0]).toBe(left);
        expect(await contents(second)).toBe('# Kept\nEDITED');
      });

      it('as it is committed: that is asked about, and then in the copy', async () => {
        onceBefore(world, isCommit, edit);
        const { outcome, agreed } = await goOn();
        expect(outcome).toMatchObject(done);
        expect(names(agreed).filter(name => name === 'note:my-note')).toHaveLength(2); // as it was, and as it is
        expect(await contents(first)).toBe('# Kept\nEDITED');
      });

      it('with a new version and no other change: that is in the copy', async () => {
        await noteService.updateNote(first, { content: 'mine' });
        await plantOld(world, { versions: [await oldVersion('my-note', 2, { text: 'IN BETWEEN' })] });
        expect((await goOn()).outcome).toMatchObject({ ...done, copiedNoteIds: [first] });
        expect(historyOf((await openAccount(world.server, world.account)).items, first)).toContain('IN BETWEEN');
        expect(await contents(first)).toBe('mine');
      });
    });

    it('keeps a note as a copy whose own id is good and that of a file isn\'t', async () => {
      await plantOld(world, {
        notes: [await oldNote(63, { text: 'see ![f](attachment:my-file)', attachments: [{ id: 'my-file', filename: await encrypt('f.txt'), mimeType: 'text/plain', size: 4, data: 'my-file' }] })],
        versions: [await oldVersion(63, 1)],
      });
      const first = await upgrade();
      expect(first.state === 'needsAgreement' && first.items.find(({ id }) => id === ID(63))).toMatchObject({ reason: 'badId', field: 'attachments', canCopy: true });
      const { outcome } = await agreeing(agreed => upgrade({ agreed, copyNotes: true }));
      const { items, files } = await openAccount(world.server, world.account);
      const copies = outcome.copiedNoteIds!.map(id => items.get(`note ${id}`)!);
      const copy = copies.find(({ body }) => (body as { content: string }).content.startsWith('see'))!;
      expect(copy.body).toMatchObject({ content: `see ![f](attachment:${copy.blobs[0]})` });
      expect(files.get(copy.blobs[0])).toBe('mine');
      expect([...items.values()].filter(({ noteId }) => noteId === (copy.body as { id: string }).id)).toHaveLength(1);
      expect(items.has(`note ${ID(63)}`)).toBe(false);
    });

    it('makes no copy again of a note whose copy the person has deleted for good', async () => {
      const agreed = await allShown();
      onceBefore(world, isCommit, () => answer(403));
      const [id] = (await upgrade({ agreed, copyNotes: true })).copiedNoteIds!;
      await noteService.permanentlyDeleteNote(id);
      expect(await giveUpMove((await syncRepository.getMove())!.moveId!, { pace })).toEqual({ state: 'gaveUp' });
      expect(await upgrade({ agreed, copyNotes: true })).toMatchObject(done);
      expect(await noteRepository.getById(id)).toBeFalsy();
    });
  });

  it('whose only note is damaged says so, as the password opened the account\'s key', async () => {
    await plantOld(world, { notes: [await oldNote(1, { content: '{}' })], gone: [5] });
    expect(await upgrade()).toMatchObject({ state: 'needsAgreement', items: [{ name: `note:${ID(1)}`, reason: 'unreadable' }] });
  });

  describe('is used meanwhile', () => {
    beforeEach(async () => { await plantMuch(world); });

    it('by another that writes more each time: that is no reason to stop after ten', async () => {
      let n = 0;
      world.server.before = async request => { if (isCommit(request) && ++n <= 12) await plantOld(world, { notes: [await oldNote(100 + n)] }); return undefined; };
      expect(await upgrade()).toMatchObject(done);
      expect((await expectMoved(world)).items.size).toBe(23);
    });

    it('by another device: what it adds, changes and deletes is moved as well', async () => {
      let round = 0;
      world.server.before = async request => {
        if (!isCommit(request) || ++round > 3) return undefined;
        if (round === 1) await plantOld(world, { notes: [await oldNote(1, { text: 'changed' }), await oldNote(7)], files: [43] });
        if (round === 2) { world.old.notes.delete(ID(2)); await plantOld(world, { gone: [2] }); }
        if (round === 3) await plantOld(world, { searches: [], versions: [await oldVersion(7, 1)] });
        return undefined;
      };
      expect(await upgrade()).toMatchObject(done);
      const { items, files } = await expectMoved(world);
      expect(items.get(`note ${ID(1)}`)?.body).toMatchObject({ content: 'changed' });
      expect(items.get(`note ${ID(2)}`)?.body).toMatchObject({ type: 'deletion' });
      expect(files.has(ID(43))).toBe(true);
      expect(count(world, isCommit)).toBe(5); // the first was missing a file that no note names, in an answer of its own
    });

    it('by another that deletes a note for good after its history was sent: that isn\'t missed', async () => {
      onceBefore(world, isCommit, async () => {
        world.old.notes.delete(ID(1));
        for (const key of [`${ID(1)}:1`, `${ID(1)}:2`]) world.old.versions.delete(key);
        await plantOld(world, { gone: [1] });
      });
      expect(await upgrade()).toMatchObject(done);
      const { items } = await expectMoved(world);
      expect([...items.keys()].filter(name => name.includes(ID(1)))).toEqual([`note ${ID(1)}`]);
    });

    it('by another that never stops: a hundred times, and it is kept for later', async () => {
      world.server.before = async request => { if (isCommit(request)) world.old.touch(world.old.notes.get(ID(1))!); return undefined; };
      expect(await upgrade()).toEqual({ state: 'stopped', reason: 'keepsChanging' });
      expect(count(world, isCommit)).toBe(100);
      world.server.before = undefined;
      world.server.requests = [];
      expect(await upgrade()).toMatchObject(done);
      expect(count(world, isItems)).toBe(1); // only what changed
    });

    it('by another that changes the password: only whoever knows it goes on, with what was sent', async () => {
      world.old.blobs.delete(ID(44));
      onceBefore(world, isCommit, async () => { world.old.putKey(await wrappedOld(OTHER_PASSWORD)); });
      expect(await upgrade()).toEqual({ state: 'needsPassword' });
      const { keyId } = (await syncRepository.getMove())!;
      world.server.requests = [];
      expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
      expect(count(world, isItems) + count(world, isFile)).toBe(0);
      expect((await expectMoved(world, OTHER_PASSWORD)).keys.keyId).toBe(keyId);
    });

    it('by another that gives the key anew under the same password: nobody is asked', async () => {
      onceBefore(world, isCommit, async () => { world.old.putKey(await wrappedOld(PASSWORD)); });
      expect(await upgrade()).toMatchObject(done);
      await expectMoved(world);
    });

    it('by this one, which can write: that goes up once it has joined', async () => {
      let id = '';
      onceBefore(world, isItems, async () => { ({ id } = await noteService.createNote('written meanwhile', [])); });
      expect(await upgrade()).toMatchObject(done);
      expect((await openAccount(world.server, world.account)).items.get(`note ${id}`)?.body).toMatchObject({ content: 'written meanwhile' });
    });

    it('by this one, which changes its password: the account gets the new one', async () => {
      onceBefore(world, isList, async () => { await changePassword(PASSWORD, OTHER_PASSWORD); });
      const outcome = await upgrade();
      // The old key was given that password too, and only it says so
      if (outcome.state === 'needsPassword') expect(await upgrade({ password: OTHER_PASSWORD })).toMatchObject(done);
      else expect(outcome).toMatchObject(done);
      await expectMoved(world, OTHER_PASSWORD);
      await syncSealed(world.account);
      expect(await syncRepository.getSealedDevice()).not.toHaveProperty('passwordChangedElsewhere');
      expect(await syncRepository.getSealedDevice()).not.toHaveProperty('owedKey');
    });

    it('by no sync of this device', async () => {
      let others: unknown;
      onceBefore(world, isItems, async () => { others = [await syncSealed(world.account), await upgrade(), await giveUpMove('x', { pace })]; });
      expect(await upgrade()).toMatchObject(done);
      expect(others).toMatchObject([{ stopped: 'alreadySyncing' }, { state: 'syncIsRunning' }, { state: 'syncIsRunning' }]);
    });
  });

  it('isn\'t moved while a sync runs', async () => {
    expect(await alone(() => upgrade())).toEqual({ state: 'syncIsRunning' });
    expect(count(world, isStart)).toBe(0);
  });

  it('is read again from the start if the server has something that no page named', async () => {
    await plantMuch(world);
    onceBefore(world, isCommit, () => answer(409, 'copy_incomplete', { absent: { items: [{ kind: 'note', id: ID(1) }], blobs: [] } }));
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
    const cursors = world.server.requests.filter(({ path }) => path === '/api/v1/sync/pull').map(({ body }) => (body as { cursor: string }).cursor);
    expect(cursors.filter(cursor => cursor === '')).toHaveLength(2);
  });

  it('asks for its files one at a time, and never for what a page could bring', async () => {
    await plantMuch(world);
    await plantOld(world, { files: [70, 71, 72] });
    const before = world.server.fetch;
    let inFlight = 0;
    let most = 0;
    vi.stubGlobal('fetch', async (...args: Parameters<typeof before>) => {
      const isOfFile = /attachments|blobs/.test(String(args[0]));
      if (isOfFile) most = Math.max(most, ++inFlight);
      try { return await before(...args); } finally { if (isOfFile) inFlight--; }
    });
    await attachmentRepository.storeBlob(ID(40), new ArrayBuffer(4));
    expect(await upgrade()).toMatchObject(done);
    expect(most).toBe(1);
    expect(world.server.requests.find(({ path }) => path === '/api/v1/sync/pull')!.body).toMatchObject({ cursor: '', knownNoteIds: [], knownAttachmentIds: [ID(40)] });
  });
});

describe('a sealed account', () => {
  let world: JoinedVault;
  beforeEach(async () => { world = await sealedWorld(); });

  it('gets another key, and nothing opens with the one before', async () => {
    const before = await openAccount(world.server, world.account);
    expect(await replaceKey({ newPassword: PASSWORD })).toMatchObject({ ...done, leftBehind: 0 });
    const after = await openAccount(world.server, world.account);
    expect(world.server.vaultOf(world.account)).toMatchObject({ generation: 2, keyId: after.keys.keyId });
    expect(after.keys.keyId).not.toBe(before.keys.keyId);
    expect([...after.items].map(([name, { body, blobs, noteId }]) => [name, body, blobs, noteId]).sort())
      .toEqual([...before.items].map(([name, { body, blobs, noteId }]) => [name, body, blobs, noteId]).sort());
    for (const [name, { rev, ancestors }] of after.items) {
      expect(ancestors).toHaveLength(before.items.get(name)!.ancestors.length);
      expect([rev, ...ancestors].some(each => [before.items.get(name)!.rev, ...before.items.get(name)!.ancestors].includes(each))).toBe(false);
    }
    expect(after.files).toEqual(before.files);
    for (const { item: { kind, id, rev, data } } of world.server.vaultOf(world.account).items.values()) {
      await expect(openItem(before.keys, { kind, id, rev }, Uint8Array.from(atob(data), char => char.charCodeAt(0)))).rejects.toThrow();
    }
    expect(await syncRepository.getSealedDevice()).toMatchObject({ generation: 2 });
    expect((await noteService.getNote(ID(1)))?.content).toBe('first');
  });

  it('is given the password that was chosen, which needn\'t be this vault\'s', async () => {
    expect(await replaceKey({ newPassword: OTHER_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    await expect(openAccount(world.server, world.account)).rejects.toThrow();
  });

  it('takes the password that it has now, and no other', async () => {
    expect(await replaceKey({ password: THIRD_PASSWORD, newPassword: PASSWORD })).toEqual({ state: 'wrongPassword' });
    world.server.vaultOf(world.account).wrappedKey = await wrappedFor(OTHER_PASSWORD);
    expect(await replaceKey()).toEqual({ state: 'needsPassword' });
    expect(count(world, isStart)).toBe(0);
    expect(await replaceKey({ password: OTHER_PASSWORD, newPassword: PASSWORD })).toMatchObject(done);
    await openAccount(world.server, world.account);
  });

  it('keeps the password that was chosen, when another device changes the one before', async () => {
    onceBefore(world, isCommit, async () => Object.assign(world.server.vaultOf(world.account), { wrappedKey: await wrappedFor(THIRD_PASSWORD), keyUpdatedAt: 'second' }) && undefined);
    expect(await replaceKey({ newPassword: PASSWORD })).toEqual({ state: 'needsPassword' });
    expect(await replaceKey({ password: THIRD_PASSWORD, newPassword: PASSWORD })).toMatchObject(done);
    await openAccount(world.server, world.account);
  });

  it('is given a new key with the changed password, though another window tells the server of that as the account is read', async () => {
    world.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await syncRepository.getSealedDevice()).toHaveProperty('owedKey');
    world.server.before = undefined;
    let sent: unknown;
    world.server.after = async ({ method, path }) => {
      if (method !== 'GET' || path !== '/api/v2/vault') return undefined;
      // The answer holds the old text already
      world.server.after = undefined;
      sent = await sealedVault.sendOwedKey();
      return undefined;
    };

    expect(await replaceKey({ password: OTHER_PASSWORD })).toMatchObject(done);

    expect(sent).toBe('inStep');
    await openAccount(world.server, world.account, OTHER_PASSWORD);
  });

  it('is given the changed password after a lost commit, in one text, however often that is sent', async () => {
    await loseReply(world, replaceKey);
    await setPassword(THIRD_PASSWORD);
    const sent: string[] = [];
    world.server.before = async ({ method, path, body }) => {
      if (method !== 'PUT' || path !== '/api/v2/vault/key') return undefined;
      sent.push((body as { wrappedKey: string }).wrappedKey);
      return sent.length < 4 ? answer(500) : undefined;
    };
    expect(await replaceKey({ password: THIRD_PASSWORD })).toMatchObject(done);
    expect([sent.length, new Set(sent).size]).toEqual([4, 1]);
    await openAccount(world.server, world.account, THIRD_PASSWORD);
    expect(await syncRepository.getSealedDevice()).not.toHaveProperty('passwordChangedElsewhere');
  });

  it('is moved with a password that was changed while the server was out of reach: it hears of that first', async () => {
    world.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    await syncSealed(world.account).catch(() => {});
    world.server.before = undefined;
    expect(await replaceKey({ password: OTHER_PASSWORD })).toMatchObject(done);
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    expect(await syncRepository.getSealedDevice()).not.toHaveProperty('owedKey');
  });

  it('is given a chosen password after another change that the server hasn\'t heard of: nobody is asked for a password', async () => {
    await syncSealed(world.account); // which notes the time of the key that is there
    world.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    world.server.before = undefined;
    expect(await replaceKey({ password: OTHER_PASSWORD, newPassword: THIRD_PASSWORD })).toMatchObject(done);
    await openAccount(world.server, world.account, THIRD_PASSWORD);
  });

  it('is moved, and then given another key by another device before this one hears of it: that it may have been is said', async () => {
    const replaced = async () => {
      // As another device does it: a new key, and a generation more
      const vault = world.server.vaultOf(world.account);
      Object.assign(vault, { keyId: 'e'.repeat(vault.keyId!.length), generation: vault.generation! + 1, wrappedKey: await wrappedFor(THIRD_PASSWORD), keyUpdatedAt: 'theirs' });
    };
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.after = undefined;
      await replaced();
      return answer(500);
    };
    expect(await replaceKey()).toEqual({ state: 'stopped', reason: 'needsKey', mayBeDone: true });
  });

  it('is given another key after a move whose answer was lost: that it may have been is said after a restart too', async () => {
    await loseReply(world, replaceKey);
    const vault = world.server.vaultOf(world.account);
    Object.assign(vault, { keyId: 'e'.repeat(vault.keyId!.length), generation: vault.generation! + 1, wrappedKey: await wrappedFor(THIRD_PASSWORD), keyUpdatedAt: 'theirs' });
    expect(await replaceKey()).toEqual({ state: 'stopped', reason: 'needsKey', mayBeDone: true });
    expect(await syncRepository.getMove()).toBeUndefined();
    // And of a later one, which has sent nothing, it isn't
    expect(await replaceKey()).toEqual({ state: 'stopped', reason: 'needsKey' });
  });

  it.each<[string, () => Response]>([
    ['fails', () => answer(500)], ['is refused', () => answer(400, 'bad_request')], ['is refused for a reason that isn\'t so', () => answer(409, 'vault_changed')],
  ])('isn\'t moved while a change of password can\'t be sent, as its sending %s: the old one would be the new key\'s', async (_how, refusal) => {
    await syncSealed(world.account); // which notes the time of the key that is there
    world.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    world.server.before = async ({ method, path }) => method === 'PUT' && path === '/api/v2/vault/key' ? refusal() : undefined;
    for (const password of [PASSWORD, OTHER_PASSWORD]) expect(await replaceKey({ password })).toMatchObject({ state: 'stopped' });
    expect(count(world, isStart)).toBe(0);
    world.server.before = undefined;
    expect(await replaceKey({ password: PASSWORD })).toEqual({ state: 'wrongPassword' });
    expect(await replaceKey({ password: OTHER_PASSWORD })).toMatchObject(done);
    await openAccount(world.server, world.account, OTHER_PASSWORD);
  });

  it('isn\'t moved with the changed password if another device has changed the account\'s since', async () => {
    await syncSealed(world.account); // which notes the time of the key that is there
    world.server.requests = [];
    world.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    world.server.before = undefined;
    Object.assign(world.server.vaultOf(world.account), { wrappedKey: await wrappedFor(THIRD_PASSWORD), keyUpdatedAt: 'theirs' });
    expect(await replaceKey({ password: OTHER_PASSWORD })).toEqual({ state: 'needsPassword' });
    expect(count(world, isStart)).toBe(0);
  });

  it('is moved by nobody who isn\'t in it, or for whom it is moved already', async () => {
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'alreadyMoved' });
    await syncRepository.leave();
    expect(await replaceKey()).toEqual({ state: 'stopped', reason: 'needsKey' });
    expect(count(world, isStart)).toBe(0);
  });

  it('is committed with a file that came after it was read, without the server having to ask for it', async () => {
    const { server, account, keys } = world;
    server.vaultOf(account).blobs.delete(ID(44)); // no note names it
    let asked = 0;
    server.before = async request => {
      if (isCommit(request)) expect(asked).toBe(2);
      return undefined;
    };
    server.after = async ({ method, path }) => {
      if (method === 'GET' && path.endsWith(`/blobs/${ID(43)}`) && ++asked === 1) server.vaultOf(account).blobs.set(ID(43), await sealBlob(keys, ID(43), bytesOf('late')));
      return undefined;
    };
    expect(await replaceKey()).toMatchObject(done);
    expect(count(world, isCommit)).toBe(1);
    expect((await openAccount(server, account)).files.get(ID(43))).toBe('late');
  });

  it('is moved with what others push meanwhile, a deletion and a late file too', async () => {
    const { server, account, keys } = world;
    let round = 0;
    server.before = async request => {
      if (!isCommit(request)) return undefined;
      round++;
      if (round === 1) {
        server.plant(account, await sealed(keys, noteBody({ content: 'second', hashChain: [token('later'), token('now')] })));
        server.vaultOf(account).blobs.set(ID(43), await sealBlob(keys, ID(43), bytesOf('late')));
      }
      if (round === 2) server.plant(account, await sealedDeletion(keys, ID(2), [token('gone'), token('theirs')]));
      return undefined;
    };
    expect(await replaceKey()).toMatchObject(done);
    const { items, files } = await openAccount(server, account);
    expect(items.get(`note ${ID(1)}`)?.body).toMatchObject({ content: 'second' });
    expect(items.get(`note ${ID(2)}`)?.body).toMatchObject({ type: 'deletion' });
    expect(files.get(ID(43))).toBe('late');
  });

  it('of which a note is deleted for good after its history was sent', async () => {
    const { server, account, keys } = world;
    onceBefore(world, isCommit, async () => {
      server.plant(account, await sealedDeletion(keys, ID(1), [token('gone'), token('now')]));
      for (const name of [...server.vaultOf(account).items.keys()]) if (name.startsWith('version ')) server.vaultOf(account).items.delete(name);
    });
    expect(await replaceKey()).toMatchObject(done);
    expect([...(await openAccount(server, account)).items.keys()].filter(name => name.includes(ID(1)))).toEqual([`note ${ID(1)}`]);
  });

  it('is synced first, as the app does it', async () => {
    settings.update(all => ({ ...all, syncEnabled: true }));
    const { id } = await noteService.createNote('unsent', []);
    const { account, server } = world;
    const order: string[] = [];
    server.before = async ({ method, path }) => { order.push(`${method} ${path}`); return undefined; };
    expect(await runMove({ purpose: 'replaceKey', password: PASSWORD, pace })).toMatchObject(done);
    expect(order.indexOf('POST /api/v2/sync/push')).toBeGreaterThan(-1);
    expect(order.indexOf('POST /api/v2/sync/push')).toBeLessThan(order.indexOf(`POST ${MOVE}`));
    expect(order.filter(path => path.includes('/api/v1/'))).toEqual([]);
    expect((await openAccount(server, account)).items.get(`note ${id}`)?.body).toMatchObject({ content: 'unsent' });
  });

  it('has a file that only its server names in the record before it is sent', async () => {
    const { server, account, keys } = world;
    server.vaultOf(account).blobs.set(ID(80), await sealBlob(keys, ID(80), bytesOf('nobody\'s')));
    const rows: unknown[] = [];
    server.before = async request => {
      if (isFile(request)) rows.push(await getDB().get(STORES.SEALED_MOVE, moveItemKey('file', request.path.split('/').at(-1)!)));
      return undefined;
    };
    expect(await replaceKey()).toMatchObject(done);
    expect(rows.length).toBeGreaterThan(3);
    expect(rows.every(row => row !== undefined)).toBe(true);
  });

  it('is asked for what its server finds missing, by name', async () => {
    const { server, account, keys } = world;
    const note = await sealed(keys, noteBody({ id: ID(9), content: 'hidden from the pull' }));
    const pulled = server.after = async ({ path }: FakeRequest, response: Response) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      const page = await response.json() as { items: { id: string }[] };
      return new Response(JSON.stringify({ ...page, items: page.items.filter(({ id }) => id !== ID(9)) }), { status: 200 });
    };
    server.plant(account, note);
    await server.vaultOf(account).blobs.set(ID(80), await sealBlob(keys, ID(80), bytesOf('nobody\'s')));
    const outcome = await replaceKey();
    expect(pulled).toBeDefined();
    expect(outcome.state).toBe('done');
    const { items, files } = await openAccount(server, account);
    expect(items.get(`note ${ID(9)}`)?.body).toMatchObject({ content: 'hidden from the pull' });
    expect(files.get(ID(80))).toBe('nobody\'s');
  });

  it('with thousands of files that nothing names gets them all', async () => {
    const { server, account, keys } = world;
    const sealedFile = await sealBlob(keys, ID(5000), bytesOf('x'));
    for (let n = 5000; n < 5000 + 12_500; n += 1250) for (let m = 0; m < 250; m++) server.vaultOf(account).blobs.set(ID(n + m), n + m === 5000 ? sealedFile : new Uint8Array(29));
    const first = await replaceKey();
    expect(first.state).toBe('needsAgreement');
  }, 30_000);

  it('of which one can\'t be read says so, and that this device has it', async () => {
    const { server, account } = world;
    await syncSealed(account);
    const held = server.vaultOf(account).items.get(`note ${ID(1)}`)!;
    held.item = { ...held.item, data: btoa('x'.repeat(60)) };
    const first = await replaceKey();
    expect(first).toMatchObject({ state: 'needsAgreement', items: [{ name: `note:${ID(1)}`, reason: 'unreadable', isHeldHere: true }] });
    expect(await replaceKey({ agreed: shownBy(first) })).toMatchObject({ ...done, leftBehind: 1 });
    expect((await openAccount(server, account)).items.get(`note ${ID(1)}`)?.body).toMatchObject({ content: 'first' });
  });

  it('with a kind that isn\'t known isn\'t moved by this version, and nothing of a move is left', async () => {
    const { server, account } = world;
    server.plant(account, { ...await sealed(world.keys, searchBody({ id: ID(70) })), kind: 'later' });
    expect(await replaceKey()).toEqual({ state: 'updateApp' });
    expect(server.vaultOf(account).move).toBeNull();
    expect(await rowsLeft()).toBe(0);
  });
});

describe('a server that refuses', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); await plantMuch(world); });

  it.each<[string, () => Response, object]>([
    ['as another device moves it', () => answer(409, 'move_in_progress', { device: 'My\u202e\n phone', lastActivity: '2026-12-01T09:00:00+00:00' }), { state: 'inProgress', device: 'My phone', lastActivity: '2026-12-01T09:00:00.000Z' }],
    ['as one without a name does', () => answer(409, 'move_in_progress', { device: null, lastActivity: 'lately' }), { state: 'inProgress', device: null }],
    ['as its operator hasn\'t let accounts move', () => answer(403, 'sealed_sync_off'), { state: 'switchedOff' }],
    ['as no generation is left', () => answer(400), { state: 'stopped', reason: 'noGenerationLeft' }],
    ['as the device was deleted', () => answer(401), { state: 'stopped', reason: 'oldServer' }],
    ['as the account is closed', () => answer(403), { state: 'stopped', reason: 'disabled' }],
  ])('to start, %s', async (_why, refusal, outcome) => {
    onceBefore(world, isStart, refusal);
    expect(await upgrade()).toEqual(outcome);
    expect(await rowsLeft()).toBe(0);
  });

  it('for want of room: it can go on once there is some', async () => {
    onceBefore(world, isFile, () => answer(507, 'storage_quota_exceeded'));
    const full = await upgrade();
    expect(full).toEqual({ state: 'overQuota', copyBytes: expect.any(Number) });
    expect(await rowsLeft()).toBeGreaterThan(1);
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
  });

  it('to take an item because of its size: without its ancestors first, and then it is left behind', async () => {
    await plantOld(world, { notes: [await oldNote(1, { hashChain: [(await oldNote(1)).contentHash!, 'an-earlier-hash-of-this'] })] });
    let isStrict = false;
    world.server.before = async request => isItems(request) && itemsIn(request).some(({ id, ancestors }) => id === ID(1) && (isStrict || ancestors.length > 0)) ? answer(413) : undefined;
    isStrict = true;
    const first = await upgrade();
    expect(first).toMatchObject({ state: 'needsAgreement', items: [{ name: `note:${ID(1)}`, reason: 'tooLarge', size: expect.any(Number), title: 'text 1', isHeldHere: false }] });
    isStrict = false;
    expect(await syncRepository.getMove().then(move => giveUpMove(move!.moveId!, { pace }))).toEqual({ state: 'gaveUp' });
    expect(await upgrade()).toMatchObject({ ...done, leftBehind: 0 });
    expect((await openAccount(world.server, world.account)).items.get(`note ${ID(1)}`)).toMatchObject({ ancestors: [] });
  });

  it('to take a note with all of its past: the oldest goes, and no more of it than has to', async () => {
    const chain = [(await oldNote(1)).contentHash!, ...Array.from({ length: 10 }, (_, n) => `an-earlier-hash-of-this-${n}`)];
    await plantOld(world, { notes: [await oldNote(1, { hashChain: chain })] });
    let all: string[] = [];
    world.server.before = async request => {
      const ancestors = isItems(request) ? itemsIn(request).find(({ id }) => id === ID(1))?.ancestors ?? [] : [];
      if (ancestors.length > all.length) all = ancestors;
      return ancestors.length > 6 ? answer(413) : undefined;
    };
    expect(await upgrade()).toMatchObject({ ...done, leftBehind: 0 });
    expect(all).toHaveLength(10);
    expect((await openAccount(world.server, world.account)).items.get(`note ${ID(1)}`)!.ancestors).toEqual(all.slice(0, 6));
  });

  it('a file because of its size: it is left behind if the person agrees, and tried again each time', async () => {
    const isIt = (request: FakeRequest) => isFile(request) && request.path.endsWith(ID(40));
    world.server.before = async request => isIt(request) ? answer(413) : undefined;
    const first = await upgrade();
    expect(first).toMatchObject({ state: 'needsAgreement', items: [{ name: `file:${ID(40)}`, reason: 'tooLarge', noteId: ID(1), size: expect.any(Number), title: 'file 40.txt' }] });
    world.server.before = undefined;
    expect(await upgrade()).toMatchObject({ ...done, leftBehind: 0 });
    await expectMoved(world);
  });

  it('whatever it is sent: nothing is left behind for that', async () => {
    world.server.before = async request => isItems(request) || isFile(request) ? answer(400) : undefined;
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'unreadableReply' });
  });

  it('so much that is left behind', async () => {
    await plantOld(world, { notes: [await oldNote('odd')] });
    world.server.before = async request => isCommit(request) ? answer(413) : undefined;
    expect((await agreeing(agreed => upgrade({ agreed }))).outcome).toEqual({ state: 'stopped', reason: 'tooMuchLeft' });
    expect(await rowsLeft()).toBeGreaterThan(1);
  });

  it('the commit, as its numbers are wrong: after ten it is no use', async () => {
    world.server.before = async request => isCommit(request) ? answer(409, 'copy_incomplete') : undefined;
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'copyIncomplete' });
    expect(count(world, isCommit)).toBe(10);
    expect(await rowsLeft()).toBeGreaterThan(1);
  });
});

describe('a server that can\'t be had', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); await plantMuch(world); });

  it.each<[string, () => Response, number]>([
    ['is busy', () => answer(503), 60_000], ['says how long it is', () => new Response('{}', { status: 429, headers: { 'Retry-After': '7' } }), 7_000],
    ['takes too long', () => answer(408), 15_000], ['has a fault', () => answer(500), 60_000],
    ['is out of reach', () => { throw new TypeError('offline'); }, 60_000],
  ])('is asked again after a wait, as it %s', async (_why, refusal, ms) => {
    const failed = new Set<string>();
    world.server.before = async ({ method, path }) => {
      if (failed.has(method + path) || world.old.isSealed) return undefined;
      failed.add(method + path);
      return refusal();
    };
    const told: (number | undefined)[] = [];
    expect(await upgrade({ onWaiting: seconds => told.push(seconds) })).toMatchObject(done);
    expect(new Set(waits)).toEqual(new Set([ms]));
    expect(told).toEqual(waits.flatMap(() => [ms / 1000, undefined]));
    world.server.before = undefined;
    await expectMoved(world);
  });

  it('ten times in a row ends it, with what it asked for', async () => {
    world.server.before = async request => isItems(request) ? new Response('{}', { status: 503, headers: { 'Retry-After': '30' } }) : undefined;
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'busy', retryAfterSeconds: 30 });
    expect([count(world, isItems), waits.length]).toEqual([10, 9]);
    world.server.before = undefined;
    expect(await upgrade()).toMatchObject(done);
  });

  it('for the answer to the commit is asked again, and it was made', async () => {
    let commits = 0;
    world.server.after = async (request, response) => isCommit(request) && response.ok && ++commits === 1 ? answer(500) : undefined;
    expect(await upgrade()).toMatchObject(done);
    expect(commits).toBe(2);
    await expectMoved(world);
  });

  it('is told every ten minutes that the move goes on', async () => {
    const sealedOne = world.server;
    sealedOne.before = async request => { if (request.path.startsWith('/api/v1/sync/attachments')) now += 11 * 60_000; return undefined; };
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isStart)).toBeGreaterThan(3);
  });
});

describe('a move that isn\'t this device\'s any more', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); await plantMuch(world); });
  const stopHalfway = async () => {
    onceBefore(world, isCommit, () => answer(403));
    expect(await upgrade()).toMatchObject({ state: 'stopped' });
    expect(await rowsLeft()).toBeGreaterThan(1);
  };
  const other = () => world.server.account(world.account);

  it('is told to be another\'s, and nothing of it is kept', async () => {
    await stopHalfway();
    world.server.forgetActivity(world.account);
    world.server.beginMove(other(), true);
    expect(await upgrade()).toMatchObject({ state: 'takenOver', device: expect.stringContaining('Device'), lastActivity: expect.any(String) });
    expect(await rowsLeft()).toBe(0);
    expect(await upgrade()).toMatchObject({ state: 'inProgress', device: expect.stringContaining('Device') });
    // And back
    expect(await upgrade({ takeOver: true })).toMatchObject({ state: 'inProgress' });
    world.server.forgetActivity(world.account);
    expect(await upgrade()).toMatchObject({ state: 'inProgress' }); // it isn't taken unasked
    expect(await upgrade({ takeOver: true })).toMatchObject(done);
    await expectMoved(world);
  });

  it('can be taken from it in the middle', async () => {
    onceBefore(world, isFile, () => { world.server.forgetActivity(world.account); world.server.beginMove(other(), true); });
    expect(await upgrade()).toMatchObject({ state: 'takenOver' });
    expect(await rowsLeft()).toBe(0);
  });

  it('can have been finished by the other, whose account it joins', async () => {
    await stopHalfway();
    const { server, account, old } = world;
    Object.assign(server.vaultOf(account), { state: 'ready', generation: 4, keyId: world.keys.keyId, wrappedKey: await wrappedFor(PASSWORD, SYNC_KEY, 4), move: null });
    old.isSealed = true;
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'needsKey' });
    expect(await rowsLeft()).toBe(0);
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
  });

  it.each([['between two calls', false], ['in the middle', true]])('is over as the account is emptied %s', async (_when, isMiddle) => {
    const empty = () => { world.server.empty(world.account); };
    if (isMiddle) {
      onceBefore(world, isFile, empty);
    } else {
      await stopHalfway();
      empty();
    }
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'serverEmpty' });
    expect(await rowsLeft()).toBe(0);
  });

  it('is begun afresh after a week without a sign of it', async () => {
    await stopHalfway();
    const { keyId } = (await syncRepository.getMove())!;
    world.server.vaultOf(world.account).move = null;
    expect(await upgrade()).toMatchObject(done);
    expect((await expectMoved(world)).keys.keyId).not.toBe(keyId);
  });

  it('keeps its key as long as the server is behind, or of another version', async () => {
    await stopHalfway();
    const before = await rowsLeft();
    await writeTogether([STORES.SEEN_ACCOUNTS], async tx => { await tx.objectStore(STORES.SEEN_ACCOUNTS).put({ generation: 9 }, USER); });
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'lowerGeneration' });
    expect(await rowsLeft()).toBe(before);
  });
});

describe('what is stored of a move', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); await plantMuch(world); });
  const stopHalfway = async () => {
    onceBefore(world, isCommit, () => answer(403));
    expect(await upgrade()).toMatchObject({ state: 'stopped' });
  };
  const keyOfMove = async () => (await syncRepository.getMove())!.wrappedPendingKey;

  it('has the key before anything is sent, and goes past a page only once that is in the copy', async () => {
    world.old.blobs.delete(ID(44));
    const held: unknown[] = [];
    world.server.before = async request => {
      if (isItems(request) || isFile(request)) held.push(await syncRepository.getMove());
      if (isCommit(request)) expect((await syncRepository.getMove())!.cursor).not.toBe('');
      return undefined;
    };
    expect(await upgrade()).toMatchObject(done);
    expect(held.length).toBeGreaterThan(3);
    const { keyId } = await openAccount(world.server, world.account).then(({ keys }) => keys);
    for (const record of held) expect(record).toMatchObject({ keyId, cursor: '', generation: 1, purpose: 'upgrade' });
  });

  it('is lost: what was sent opens with nothing, so it is given up and begun again', async () => {
    await stopHalfway();
    await getDB().clear(STORES.SEALED_MOVE);
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isEnd)).toBe(1);
    await expectMoved(world);
  });

  it('is of another move than the server has, of the same generation: its key isn\'t used again', async () => {
    await stopHalfway();
    const { keyId } = (await syncRepository.getMove())!;
    const vault = world.server.vaultOf(world.account);
    vault.move = { ...vault.move!, moveId: 'another', items: new Map(), blobs: new Map() };
    expect(await upgrade()).toMatchObject(done);
    expect((await expectMoved(world)).keys.keyId).not.toBe(keyId);
  });

  it('is of another generation than the server\'s, though the move has its name: it is begun again', async () => {
    await stopHalfway();
    world.server.vaultOf(world.account).move!.generation = 5;
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
    expect(count(world, isEnd)).toBe(1);
  });

  it('has a key that doesn\'t open: the same', async () => {
    await stopHalfway();
    await storeRows(await keyOfMove(), async (tx, record) => { await putMoveIn(tx, { ...record, wrappedPendingKey: JSON.stringify({ ciphertext: btoa('x'), iv: btoa('y') }) }); });
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isEnd)).toBe(1);
    await expectMoved(world);
  });

  it('lacks some rows: everything is read again', async () => {
    await stopHalfway();
    for (const key of [moveItemKey('note', ID(1)), moveItemKey('file', ID(41))]) await getDB().delete(STORES.SEALED_MOVE, key);
    world.server.requests = [];
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isItems)).toBe(1);
    expect(count(world, isEnd)).toBe(0);
    await expectMoved(world);
  });

  it('takes a text for the commit only as long as that is under the password of now', async () => {
    await stopHalfway();
    const record = { ...(await syncRepository.getMove())!, ownKeys: undefined };
    const keep = async (text: Partial<CommitText>) =>
      keepCommitText(await ownConnection(), record.wrappedPendingKey, { wrappedKey: 'text', isOwed: false, envelope: null, ...text }, null);
    const put = (more: object) => writeTogether([STORES.SEALED_MOVE], tx => putMoveIn(tx, { ...record, ...more }));
    const envelope = await envelopeOpenedBy(PASSWORD);

    await put({});
    expect(await keep({ envelope })).toBe(true);
    await put({ owedWrappedKey: 'owed' });
    expect(await keep({ envelope })).toBe(false); // the password was changed
    expect(await keep({ wrappedKey: 'owed before', isOwed: true })).toBe(false); // and once more
    expect((await syncRepository.getMove())!.ownKeys).toBeUndefined();
    expect(await keep({ wrappedKey: 'owed', isOwed: true })).toBe(true);
    expect((await syncRepository.getMove())!.ownKeys).toHaveLength(1);

    await put({});
    expect(await keep({ envelope: { ...envelope!, deviceSalt: 'of before' } })).toBe(false); // the vault has another lock
    expect((await syncRepository.getMove())!.ownKeys).toBeUndefined();
  });

  it('is another move\'s, or gone: nothing more is stored for the one before, nor is it taken away with that', async () => {
    await stopHalfway();
    const record = (await syncRepository.getMove())!;
    const { wrappedPendingKey } = record;
    const row = new Map([['note:new', { state: 'named' as const }]]);
    await writeTogether([STORES.SEALED_MOVE], tx => putMoveIn(tx, { ...record, wrappedPendingKey: 'another' }));
    const rows = await rowsLeft();
    await expect(settleRows(wrappedPendingKey, row, 'further')).rejects.toMatchObject({ reason: 'left' });
    await discardMove(wrappedPendingKey);
    expect(await rowsLeft()).toBe(rows);
    expect((await syncRepository.getMove())!.cursor).not.toBe('further');

    await discardMove('another');
    await expect(nameRows('another', row)).rejects.toMatchObject({ reason: 'left' });
    expect(await rowsLeft()).toBe(0);
  });

  it('has an item that is only named, as the app was closed right after that: it is settled before the commit', async () => {
    await stopHalfway();
    world.server.vaultOf(world.account).move!.items.delete(`note ${ID(1)}`);
    await settleRows(await keyOfMove(), new Map([[`note:${ID(1)}`, { state: 'named' as const }], ['note:gone-since', { state: 'named' as const }]]));
    world.server.requests = [];
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isCommit)).toBe(2); // the first lacks the file that no note names
    expect(await world.server.requests.findIndex(isItems)).toBeLessThan(world.server.requests.findIndex(isCommit));
    await expectMoved(world);
  });

  it('has an item that the server lost: it is sent again', async () => {
    await stopHalfway();
    const { move } = world.server.vaultOf(world.account);
    move!.items.delete(`note ${ID(1)}`);
    move!.blobs.delete(ID(41));
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
  });

  it('has an item that the server has another state of: the same', async () => {
    await stopHalfway();
    const { move } = world.server.vaultOf(world.account);
    const held = move!.items.get(`note ${ID(1)}`)!;
    move!.items.set(`note ${ID(1)}`, { ...held, rev: 'x'.repeat(22) });
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
  });

  it('is enough to go on with: nothing that was taken is sent twice', async () => {
    world.old.blobs.delete(ID(44));
    await stopHalfway();
    world.server.requests = [];
    expect(await upgrade()).toMatchObject(done);
    expect(count(world, isItems) + count(world, isFile)).toBe(0);
    await expectMoved(world);
  });

  it('says which files of a page are in the copy, so none of them goes twice', async () => {
    const person = new AbortController();
    const files = () => world.server.requests.filter(isFile).map(({ path }) => path.split('/').at(-1));
    world.server.after = async () => { if (files().length === 2) person.abort(); return undefined; };
    expect(await upgrade({ signal: person.signal })).toEqual({ state: 'stopped', reason: 'cancelled' });
    world.server.after = undefined;
    expect(await upgrade()).toMatchObject(done);
    expect(new Set(files()).size).toBe(4);
    // The second's answer came too late to be stored
    expect(files().length).toBeLessThanOrEqual(5);
    expect(files().filter(id => id === files()[0])).toHaveLength(1);
    await expectMoved(world);
  });

  it('goes with the account, and a move of it ends', async () => {
    onceBefore(world, isFile, async () => { await syncRepository.clearAll(); });
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'left' });
    expect(await rowsLeft()).toBe(0);
  });
});

describe('the person', () => {
  let world: OldWorld;
  beforeEach(async () => { world = await oldWorld(); await plantMuch(world); });

  it('can stop it, and go on later', async () => {
    const person = new AbortController();
    onceBefore(world, isFile, () => { person.abort(); });
    expect(await upgrade({ signal: person.signal })).toEqual({ state: 'stopped', reason: 'cancelled' });
    expect(await upgrade({ signal: person.signal })).toEqual({ state: 'stopped', reason: 'cancelled' });
    expect(await rowsLeft()).toBeGreaterThan(1);
    expect(await upgrade()).toMatchObject(done);
    await expectMoved(world);
  });

  it('isn\'t told that nothing came of it if this device can\'t read its own storage after the commit', async () => {
    world.old.blobs.delete(ID(44));
    world.server.after = async (request, response) => {
      if (isCommit(request) && response.ok) vi.spyOn(syncRepository, 'getMove').mockRejectedValue(new Error('storage'));
      return undefined;
    };
    expect(await runMove({ purpose: 'upgrade', password: PASSWORD, pace, sync: async () => {} })).toMatchObject({ state: 'stopped', reason: 'failed', mayBeDone: true });
    vi.mocked(syncRepository.getMove).mockRestore();
    expect(await upgrade()).toMatchObject(done);
  });

  it('stops it during the sync before it: nothing is begun, and it isn\'t said before that sync has ended', async () => {
    const person = new AbortController();
    let hasEnded = false;
    const outcome = await upgrade({
      signal: person.signal,
      sync: async () => { person.abort(); await new Promise(resolve => { setTimeout(resolve); }); hasEnded = true; },
    });
    expect([outcome, hasEnded]).toEqual([{ state: 'stopped', reason: 'cancelled' }, true]);
    expect(count(world, isStart)).toBe(0);
  });

  it('can\'t stop the joining after it: that ends, and the account is said to have moved', async () => {
    world.old.blobs.delete(ID(44));
    const person = new AbortController();
    onceBefore(world, ({ method, path }) => method === 'POST' && path === '/api/v2/sync/pull' && count(world, isCommit) > 0, () => { person.abort(); });
    expect(await upgrade({ signal: person.signal })).toMatchObject(done);
    expect(person.signal.aborted).toBe(true);
    expect(await syncRepository.isJoined()).toBe(true);
  });

  it('can\'t stop a commit that is on its way: what came of it is found out', async () => {
    const person = new AbortController();
    world.old.blobs.delete(ID(44)); // nothing names it, so the first commit would be refused
    onceBefore(world, isCommit, () => { person.abort(); });
    expect(await upgrade({ signal: person.signal })).toMatchObject(done);
  });

  it('can stop it while the answer to the commit is lost: it says that the account has moved, or that it may have', async () => {
    world.old.blobs.delete(ID(44));
    const person = new AbortController();
    const impatient = { now: () => now, wait: async () => { person.abort(); } };
    let isOffline = true;
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.before = async () => { if (isOffline) throw new TypeError('offline'); return undefined; };
      return answer(500);
    };
    expect(await upgrade({ signal: person.signal, pace: impatient })).toEqual({ state: 'stopped', reason: 'cancelled', mayBeDone: true });
    isOffline = false;
    expect(await upgrade()).toMatchObject(done);

    await closeVault();
    world = await oldWorld();
    world.server.after = async (request, response) => isCommit(request) && response.ok ? answer(500) : undefined;
    const again = new AbortController();
    expect(await upgrade({ signal: again.signal, pace: { now: () => now, wait: async () => { again.abort(); } } })).toMatchObject(done);
  });

  describe('isn\'t told that nothing came of it while that isn\'t known', () => {
    /** The answer to the first commit is lost, and then something else comes */
    const loseFirst = (isMade: boolean, then: (request: FakeRequest) => Response | undefined) => {
      let commits = 0;
      const lose = (request: FakeRequest) => isCommit(request) && ++commits === 1;
      if (isMade) world.server.after = async (request, response) => {
        if (!response.ok || !lose(request)) return undefined;
        world.server.before = async next => then(next);
        return answer(500);
      };
      else world.server.before = async request => commits > 0 ? then(request) : lose(request) ? answer(500) : undefined;
    };
    beforeEach(() => { world.old.blobs.delete(ID(44)); });

    it.each<[string, boolean, (request: FakeRequest) => Response | undefined, object]>([
      ['and the next is refused, as the device isn\'t let in any more', true, () => answer(403), { state: 'stopped', reason: 'disabled' }],
      ['and the next is refused, as it was switched off', true, () => answer(403, 'sealed_sync_off'), { state: 'switchedOff' }],
      ['and then there is no room', true, () => answer(507, 'storage_quota_exceeded'), { state: 'overQuota' }],
      ['and then this device is taken off the account', true, () => answer(401), { state: 'stopped' }],
      ['and the next is refused as nonsense', true, () => answer(400), { state: 'stopped' }],
      ['and then nothing is found', true, () => answer(404), { state: 'stopped' }],
      ['and the next is refused, though the vault says that it was made', true, request => isCommit(request) ? answer(403) : undefined, { state: 'done' }],
      ['and it wasn\'t made, as far as the vault says', false, request => isCommit(request) ? answer(403) : undefined, { state: 'stopped', reason: 'disabled' }],
    ])('if an answer to the commit was lost %s', async (_what, isMade, then, outcome) => {
      loseFirst(isMade, then);
      expect(await upgrade()).toMatchObject({ ...outcome, ...(!('state' in outcome && outcome.state === 'done') && { mayBeDone: true }) });
      // Also after a restart, and if it is to be given up
      const moveId = (await syncRepository.getMove())?.moveId;
      if (moveId) {
        world.server.before = async () => answer(403);
        expect(await giveUpMove(moveId, { pace })).toMatchObject({ state: 'stopped', mayBeDone: true });
      }
      world.server.before = world.server.after = undefined;
      if (moveId) expect(await upgrade()).toMatchObject(done);
      expect(await syncRepository.getMove()).toBeUndefined();
    });

    const switchOff = async () => { await syncRepository.updateMetadata({ syncEnabled: false }); };
    it.each<[string, boolean, (person: AbortController) => void | Promise<void>, object]>([
      ['but is, if it is stopped right before the only one is sent', false, person => person.abort(), { reason: 'cancelled' }],
      ['but is, if sync is switched off right before the only one is sent', false, switchOff, { reason: 'left' }],
      ['if it is stopped right before the next one is sent, after one without an answer', true, person => person.abort(), { reason: 'cancelled', mayBeDone: true }],
      ['if sync is switched off right before the next one is sent, after one without an answer', true, switchOff, { reason: 'left', mayBeDone: true }],
    ])('%s', async (_what, hasLost, act, outcome) => {
      const person = new AbortController();
      let kept = 0;
      const keep = sealedVault.keepCommitText;
      const keeping = vi.spyOn(sealedVault, 'keepCommitText').mockImplementation(async (...args) => {
        const isKept = await keep(...args);
        if (++kept === (hasLost ? 2 : 1)) await act(person);
        return isKept;
      });
      // The first is lost, and the second refused for something that it goes on after
      if (hasLost) {
        let commits = 0;
        world.server.before = async request => !isCommit(request) ? undefined : ++commits === 1 ? answer(500) : answer(409, 'copy_changed');
      }
      expect(await upgrade({ signal: person.signal })).toEqual({ state: 'stopped', ...outcome });
      expect(count(world, isCommit)).toBe(hasLost ? 2 : 0);
      expect((await syncRepository.getMove())?.isCommitSent).toBe(hasLost ? true : undefined);
      keeping.mockRestore();
      world.server.before = undefined;
      await syncRepository.updateMetadata({ syncEnabled: true });
      expect(await upgrade()).toMatchObject(done);
    });

    it('but is, once the server has refused the only one that was sent', async () => {
      onceBefore(world, isCommit, () => answer(403));
      expect(await upgrade()).toEqual({ state: 'stopped', reason: 'disabled' });
    });
  });

  it.each([
    ['before it is committed: nothing more is asked, and the account is as it was', isItems, { state: 'stopped', reason: 'left' }, 'legacy'],
    ['as it is committed: it says that it moved', isCommit, { state: 'stopped', reason: 'left', mayBeDone: true }, 'ready'],
  ])('can switch sync off %s', async (_when, is, outcome, state) => {
    world.old.blobs.delete(ID(44));
    let isOff = false;
    world.server.before = async request => {
      if (isOff) throw new Error(`it still asks for ${request.path}`);
      if (is(request)) { isOff = true; await syncRepository.updateMetadata({ syncEnabled: false }); }
      return undefined;
    };
    expect(await upgrade()).toEqual(outcome);
    expect(world.server.vaultOf(world.account).state).toBe(state);
    world.server.before = undefined;
    await syncRepository.updateMetadata({ syncEnabled: true });
    expect(await upgrade()).toMatchObject(done);
  });

  it('can lock the app, which ends it', async () => {
    onceBefore(world, isFile, () => { keyManager.clearMasterKey(); });
    expect(await upgrade()).toEqual({ state: 'stopped', reason: 'locked' });
  });

  it('is told four times a second at most, and at the end', async () => {
    await plantOld(world, { notes: await Promise.all(Array.from({ length: 300 }, (_, n) => oldNote(n + 100))) });
    const told: number[] = [];
    world.server.before = async () => { now += 20; return undefined; };
    expect(await upgrade({ onProgress: () => told.push(now) })).toMatchObject(done);
    expect(told.length).toBeGreaterThan(1);
    expect(told.slice(1, -1).every((at, index) => at - told[index] >= 250)).toBe(true);
  });

  describe('gives it up', () => {
    const stopHalfway = async () => {
      onceBefore(world, isCommit, () => answer(403));
      await upgrade();
      return (await syncRepository.getMove())!.moveId!;
    };

    it('and the account is as it was', async () => {
      const moveId = await stopHalfway();
      expect(await giveUpMove(moveId, { pace })).toEqual({ state: 'gaveUp' });
      expect(world.server.vaultOf(world.account)).toMatchObject({ state: 'legacy', move: null });
      expect(await rowsLeft()).toBe(0);
      expect(await giveUpMove(moveId, { pace })).toEqual({ state: 'gaveUp' });
      expect(await upgrade()).toMatchObject(done);
    });

    it('and the answer is lost', async () => {
      const moveId = await stopHalfway();
      let ends = 0;
      world.server.after = async request => isEnd(request) && ++ends === 1 ? answer(500) : undefined;
      expect(await giveUpMove(moveId, { pace })).toEqual({ state: 'gaveUp' });
      expect(await rowsLeft()).toBe(0);
    });

    it('but it had gone through: nothing is deleted, and it is finished', async () => {
      await loseReply(world, upgrade);
      const record = (await syncRepository.getMove())!;
      expect(await giveUpMove(record.moveId!, { pace })).toEqual({ state: 'committed' });
      expect(count(world, isEnd)).toBe(0);
      expect(await syncRepository.getMove()).toMatchObject({ keyId: record.keyId });
      expect(await upgrade()).toMatchObject(done);
      await expectMoved(world);
    });

    it('but it is a move from before: the one that this device has now is kept', async () => {
      await stopHalfway();
      const [record, rows] = [await syncRepository.getMove(), await rowsLeft()];
      expect(await giveUpMove('before', { pace })).toEqual({ state: 'gaveUp' });
      expect(await syncRepository.getMove()).toEqual(record);
      expect(await rowsLeft()).toBe(rows);
      expect(await upgrade()).toMatchObject(done);
      expect(count(world, ({ method }) => method === 'DELETE')).toBe(1); // of the one before
    });

    it('but the commit gets there only once it was asked: the key is kept', async () => {
      world.old.blobs.delete(ID(44));
      const { fetch } = world.server;
      let commit: (() => Promise<Response>) | undefined;
      vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
        if (!String(url).endsWith('/commit')) return fetch(url, init);
        commit ??= () => fetch(url, { ...init, signal: undefined });
        throw new TypeError('offline');
      });
      expect(await upgrade()).toMatchObject({ state: 'stopped', reason: 'offline' });
      vi.stubGlobal('fetch', fetch);
      const record = (await syncRepository.getMove())!;
      onceBefore(world, isEnd, async () => { expect((await commit!()).status).toBe(200); });
      expect(await giveUpMove(record.moveId!, { pace })).toEqual({ state: 'committed' });
      expect(await syncRepository.getMove()).toMatchObject({ keyId: record.keyId });
      expect(await upgrade()).toMatchObject(done);
      await expectMoved(world);
    });

    it('and is told that it waits for the server, and can stop that', async () => {
      const moveId = await stopHalfway();
      const before = await rowsLeft();
      world.server.before = async () => { throw new TypeError('offline'); };
      const person = new AbortController();
      const told: (number | undefined)[] = [];
      const onWaiting = (seconds?: number) => { told.push(seconds); if (told.length === 3) person.abort(); };
      expect(await giveUpMove(moveId, { pace, signal: person.signal, onWaiting })).toEqual({ state: 'stopped', reason: 'cancelled' });
      expect(told).toEqual([60, undefined, 60]);
      expect(await rowsLeft()).toBe(before);
    });

    it('but the server can\'t be had: everything is kept', async () => {
      const moveId = await stopHalfway();
      const before = await rowsLeft();
      for (const is of [() => true, isEnd]) {
        world.server.before = async request => is(request) ? answer(503) : undefined;
        expect(await giveUpMove(moveId, { pace })).toMatchObject({ state: 'stopped', reason: 'busy' });
        expect(await rowsLeft()).toBe(before);
      }
    });
  });
});

describe('a move that went through without this device hearing of it', () => {
  let world: JoinedVault;
  beforeEach(async () => {
    world = await sealedWorld();
    await loseReply(world, () => replaceKey({ newPassword: OTHER_PASSWORD }));
  });

  it('is finished, and the server asked to finish deleting', async () => {
    expect(await replaceKey({ newPassword: OTHER_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
    expect([count(world, isCommit), count(world, isStart), count(world, isEnd)]).toEqual([1, 0, 0]);
    expect(await rowsLeft()).toBe(0);
    await openAccount(world.server, world.account, OTHER_PASSWORD);
  });

  it('is finished though that isn\'t to be had, and it says so', async () => {
    world.server.before = async request => isCommit(request) ? answer(500) : undefined;
    expect(await replaceKey({ newPassword: OTHER_PASSWORD })).toMatchObject({ ...done, mayHoldOldCopies: true });
  });


  it('isn\'t joined with a mistyped password, which says so, and the passwords aren\'t taken to differ for it', async () => {
    expect(await replaceKey({ password: THIRD_PASSWORD })).toMatchObject({ state: 'done', join: { state: 'wrongPassword', hasOwnKey: true } });
    expect(await syncRepository.getSealedDevice()).not.toHaveProperty('passwordChangedElsewhere');
    expect(await replaceKey({ password: OTHER_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
  });

  it('is joined with this device\'s own key, where another has joined it and changed the password', async () => {
    const { server, account } = world;
    const { syncKey, record } = (await syncRepository.openMove())!;
    const { wrapSyncKey } = await import('./sealedFormat');
    Object.assign(server.vaultOf(account), { wrappedKey: await wrapSyncKey(syncKey, THIRD_PASSWORD, USER, record.generation), keyUpdatedAt: 'theirs' });
    expect(await replaceKey()).toMatchObject({ ...done, join: { passwordDiffers: true } });
    await openAccount(server, account, THIRD_PASSWORD);
  });

  it('is joined by the password, where the key that is stored here is damaged', async () => {
    await storeRows((await syncRepository.getMove())!.wrappedPendingKey, async (tx, record) => { await putMoveIn(tx, { ...record, wrappedPendingKey: JSON.stringify({ ciphertext: btoa('x'), iv: btoa('y') }) }); });
    expect(await replaceKey({ newPassword: OTHER_PASSWORD })).toMatchObject({ state: 'done', join: { state: 'joined' } });
  });
});

/** What the account was given stays, and this device remembers that its own is another */
describe.each(['upgrade', 'replaceKey'] as const)('%s under a password that isn\'t this vault\'s', purpose => {
  let world: JoinedVault;
  const isOldKey = ({ method, path }: FakeRequest) => method === 'PUT' && path.startsWith('/api/v1/');
  const go = (over: Partial<MoveOptions> = {}) => run(purpose, { ...(purpose === 'upgrade' ? { password: OTHER_PASSWORD } : { newPassword: OTHER_PASSWORD }), ...over });
  const expectKept = async (own = PASSWORD) => {
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    expect(await checkServerPassword(own)).toBe('changedElsewhere'); // as at the next unlock
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ passwordChangedElsewhere: true });
    expect(await syncRepository.getSealedDevice()).not.toHaveProperty('owedKey');
  };
  beforeEach(async () => {
    world = purpose === 'upgrade' ? await oldWorld() : await sealedWorld();
    if (purpose !== 'upgrade') return;
    await plantMuch(world as OldWorld);
    (world as OldWorld).old.putKey(await wrappedOld(OTHER_PASSWORD));
  });

  it('isn\'t put under this vault\'s at the next unlock', async () => {
    expect(await go()).toMatchObject({ ...done, join: { passwordDiffers: true } });
    await expectKept();
  });

  it('isn\'t put under this vault\'s when a lost commit is finished with that', async () => {
    await loseReply(world, go);
    expect(await join(PASSWORD)).toMatchObject({ state: 'wrongPassword', hasOwnKey: true });
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    expect(await run(purpose, {})).toMatchObject({ ...done, join: { passwordDiffers: true } });
    await expectKept();
  });

  it('isn\'t put under this vault\'s by a change of that after a lost commit', async () => {
    await loseReply(world, go);
    await changePassword(PASSWORD, THIRD_PASSWORD);
    await openAccount(world.server, world.account, OTHER_PASSWORD);
    expect(await run(purpose, { password: THIRD_PASSWORD })).toMatchObject({ ...done, join: { passwordDiffers: true } });
    await expectKept(THIRD_PASSWORD);
  });

  it.each([['before it is sent', isItems], ['as it is committed', isCommit]])('keeps it though this vault\'s is changed %s', async (_when, is) => {
    let isChanged = false;
    world.server.before = async request => {
      if (isOldKey(request)) return answer(500); // or the account would get that one before it is moved
      if (isChanged || !is(request)) return undefined;
      isChanged = true;
      await changePassword(PASSWORD, THIRD_PASSWORD);
      return undefined;
    };
    expect(await go()).toMatchObject({ ...done, join: { passwordDiffers: true } });
    world.server.before = undefined;
    await expectKept(THIRD_PASSWORD);
    await syncSealed(world.account);
    await expectKept(THIRD_PASSWORD);
  });
});

it.each(['upgrade', 'replaceKey'] as const)('%s: a commit that gets there just before the next start isn\'t thrown away', async purpose => {
  const world = purpose === 'upgrade' ? await oldWorld() : await sealedWorld();
  const vault = () => world.server.vaultOf(world.account);
  const { fetch } = world.server;
  let held: (() => Promise<Response>) | undefined;
  let isOffline = false;
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    if (String(url).endsWith('/commit') && !held) {
      isOffline = true;
      held = () => fetch(url, { ...init, signal: undefined });
    }
    if (isOffline) throw new TypeError('offline');
    if (init.method === 'POST' && String(url).endsWith(MOVE)) await held?.();
    return fetch(url, init);
  });
  if (purpose === 'replaceKey') vault().blobs.delete(ID(44));
  expect(await run(purpose, {})).toMatchObject({ state: 'stopped', reason: 'offline', mayBeDone: true });
  isOffline = false;
  const { keyId } = (await syncRepository.getMove())!;
  expect(await run(purpose, {})).toMatchObject(done);
  expect([vault().keyId, vault().move, (await syncRepository.getSealedDevice())?.keyId]).toEqual([keyId, null, keyId]);
});
