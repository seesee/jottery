/** The files of a sealed sync: up before what names them, down after it, one at a time, and what becomes of those that don't make it */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import type { WireItem } from '../../test/sealedAcceptance';
import { closeVault, DAY, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, sealed, sealedDeletion, synced, token, type JoinedVault } from '../../test/sealedVault';
import { arrivedAttachments, settings } from '../stores/appStore';
import type { Attachment, Note, NoteVersion } from '../types';
import { attachmentService } from './attachmentService';
import { resolveKeepBoth } from './conflictService';
import { getDB, STORES } from './db';
import { noteService } from './noteService';
import { sealFile } from './sealedItems';
import { syncSealed } from './sealedSync';
import { lostUploadsKey, syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { repairAttachment, resetVaultHealth, serverMissingAttachments } from './vaultHealthService';

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
  resetVaultHealth();
});

const isPut = ({ method }: FakeRequest) => method === 'PUT';
const isBlobGet = ({ method, path }: FakeRequest) => method === 'GET' && path.startsWith('/api/v2/blobs/');
const isPush = ({ path }: FakeRequest) => path === '/api/v2/sync/push';
const paths = (which: (request: FakeRequest) => boolean) => vault.server.requests.filter(which).map(({ path }) => path.split('/').at(-1));
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const blobs = () => vault.server.vaultOf(vault.account).blobs;
const later = (ms: number) => vi.setSystemTime(new Date(Date.now() + ms));
const file = (text: string) => attachmentService.addAttachment(new File([text], `${text}.txt`, { type: 'text/plain' }));
const contents = async (attachment: Attachment) => (await attachmentService.getAttachmentData(attachment)).text();
const inBody = ({ id }: { id: string }, over = {}) => ({ id, filename: 'a.txt', mimeType: 'text/plain', size: 5, createdAt: EARLIER, extra: {}, ...over });

async function noteWith(...texts: string[]): Promise<{ note: Note; files: Attachment[] }> {
  const files: Attachment[] = [];
  for (const text of texts) files.push(await file(text));
  return { note: await noteService.createNote('with files', [], { attachments: files }), files };
}

/** Put a file on the server as another device would, and take it from this one */
async function onlyThere({ id }: Attachment): Promise<void> {
  const stored = (await getDB().get(STORES.ATTACHMENTS, id))!;
  blobs().set(id, await sealFile(id, stored, vault.keys));
  await getDB().delete(STORES.ATTACHMENTS, id);
}

describe('files that go up', () => {
  it('go before the note that names them, once, and can be opened by another device', async () => {
    const { note, files } = await noteWith('one', 'two');
    await synced(vault);
    expect(vault.server.requests.filter(request => isPut(request) || isPush(request)).map(({ method }) => method)).toEqual(['PUT', 'PUT', 'POST']);
    expect([...blobs().keys()].sort()).toEqual(files.map(({ id }) => id).sort());
    vault.server.requests = [];
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    expect(paths(isPut)).toEqual([]);

    await getDB().clear(STORES.ATTACHMENTS);
    await getDB().clear(STORES.NOTES);
    vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
    await synced(vault);
    expect(await Promise.all(files.map(contents))).toEqual(['one', 'two']);
  });

  it('are not sent for a note that waits in a conflict, nor for versions that stay here', async () => {
    const { note } = await noteWith('one');
    const old = await file('two');
    await getDB().put(STORES.SYNC_METADATA, { noteId: note.id, lastSyncStatus: 'conflict', conflictData: { noteId: note.id, serverContentHash: token('x'), serverCreatedAt: EARLIER, detectedAt: NOW } } as never, `note:${note.id}`);
    const other = await noteService.createNote('other');
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: `${other.id}:local:${ID(3)}`, noteId: other.id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [old], reason: 'sync' } as NoteVersion);
    await synced(vault);
    expect(paths(isPut)).toEqual([]);
  });

  it('that only an old version names go too', async () => {
    const note = await noteService.createNote('other');
    const old = await file('two');
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(3), noteId: note.id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [old], reason: 'sync', contentHash: token('v') } as NoteVersion);
    await synced(vault);
    expect(paths(isPut)).toEqual([old.id]);
  });

  it('that nothing names stay here', async () => {
    await file('nobody\'s');
    await synced(vault);
    expect(paths(isPut)).toEqual([]);
  });

  it.each<[string, () => Promise<Response>]>([
    ['lost', async () => { throw new TypeError('Failed to fetch'); }], ['a 502', async () => json({}, 502)],
  ])('are sent again after an answer that never came (%s)', async (_what, answer) => {
    const { files } = await noteWith('one');
    vault.server.after = async request => isPut(request) ? answer() : undefined;
    expect((await syncSealed(vault.account)).stopped).toBeDefined();
    expect(await syncRepository.getSent('file')).toEqual(new Set());
    expect(paths(isPush)).toEqual([]);
    vault.server.after = undefined;
    vault.server.requests = [];
    await synced(vault);
    expect(paths(isPut)).toEqual([files[0].id]);
    expect(await syncRepository.getSent('file')).toEqual(new Set([files[0].id]));
  });
});

describe('a file that the server doesn\'t take', () => {
  it('for its size is held back, and its note goes without it', async () => {
    const { note, files } = await noteWith('too big', 'small');
    vault.server.before = async request => isPut(request) && request.path.endsWith(files[0].id) ? json({}, 413) : undefined;
    const outcome = await synced(vault);
    expect(outcome.heldBack).toEqual([{ kind: 'file', id: files[0].id, reason: 'too_large', at: NOW }]);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
    expect([...blobs().keys()]).toEqual([files[1].id]);

    vault.server.requests = [];
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    expect(paths(isPut)).toEqual([]);
    later(DAY);
    vault.server.before = undefined;
    expect((await synced(vault)).heldBack).toEqual([]);
    expect(blobs().size).toBe(2);
  });

  it('that is stored here in no way that it could be is held back, and nothing is sent', async () => {
    const { files } = await noteWith('one');
    await getDB().put(STORES.ATTACHMENTS, new TextEncoder().encode('not a file').buffer as ArrayBuffer, files[0].id);
    expect((await synced(vault)).heldBack).toMatchObject([{ kind: 'file', id: files[0].id }]);
    expect(paths(isPut)).toEqual([]);
  });

  it('as bad is only to blame once it takes something else', async () => {
    const { files } = await noteWith('one');
    vault.server.before = async request => isPut(request) ? json({}, 400) : undefined;
    expect((await synced(vault)).heldBack).toMatchObject([{ kind: 'file', id: files[0].id, reason: 'bad_request' }]);
  });

  it('for want of room is tried again once the deletions have made some', async () => {
    const gone = await noteService.createNote('gone');
    await synced(vault);
    await noteService.permanentlyDeleteNote(gone.id);
    const { files } = await noteWith('one');
    vault.server.isFull = true;
    vault.server.after = async request => {
      if (isPush(request)) vault.server.isFull = false;
      return undefined;
    };
    await synced(vault);
    expect(blobs().has(files[0].id)).toBe(true);
    // The deletion, the file, and only then the note that names it
    expect(vault.server.requests.filter(request => isPut(request) || isPush(request)).slice(-4).map(({ method }) => method)).toEqual(['PUT', 'POST', 'PUT', 'POST']);
    vault.server.isFull = true;
    await noteWith('two');
    expect((await syncSealed(vault.account)).stopped).toBe('overQuota');
  });
});

describe('a file whose upload loses the connection', () => {
  const lose = (id: string) => {
    vault.server.before = async request => {
      if (isPut(request) && request.path.endsWith(id)) throw new TypeError('Failed to fetch');
      return undefined;
    };
  };
  const lost = async (id: string) => (await getDB().get(STORES.SEALED_SYNC, lostUploadsKey(id)) as { lost: number } | undefined)?.lost;

  it('three times in a row is held back like one that is too large, and the rest goes on', async () => {
    const { note, files } = await noteWith('huge', 'small');
    lose(files[0].id);
    expect((await syncSealed(vault.account)).stopped).toBe('offline');
    expect((await syncSealed(vault.account)).stopped).toBe('offline');
    expect(await lost(files[0].id)).toBe(2);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeUndefined();

    const outcome = await synced(vault);
    expect(outcome.heldBack).toEqual([{ kind: 'file', id: files[0].id, reason: 'offline', at: NOW }]);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
    expect(blobs().has(files[1].id)).toBe(true);
    expect(await lost(files[0].id)).toBeUndefined();

    // A day later it has three tries again
    later(DAY);
    expect((await syncSealed(vault.account)).stopped).toBe('offline');
    expect(await lost(files[0].id)).toBe(1);
  });

  it('counts only in a row: any other end starts again', async () => {
    const { files } = await noteWith('huge');
    lose(files[0].id);
    await syncSealed(vault.account);
    await syncSealed(vault.account);
    vault.server.before = async request => isPut(request) ? json({}, 503) : undefined;
    await syncSealed(vault.account);
    expect(await lost(files[0].id)).toBeUndefined();
    lose(files[0].id);
    expect((await syncSealed(vault.account)).stopped).toBe('offline');
    expect((await syncSealed(vault.account)).heldBack).toEqual([]);
  });

  it('and then goes up starts again too', async () => {
    const { files } = await noteWith('huge');
    lose(files[0].id);
    await syncSealed(vault.account);
    vault.server.before = undefined;
    await synced(vault);
    expect(await lost(files[0].id)).toBeUndefined();
  });

  it('is not held back for a device that has no connection at all', async () => {
    await noteWith('huge');
    vault.server.before = async () => { throw new TypeError('Failed to fetch'); };
    for (let n = 0; n < 5; n++) expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'offline', heldBack: [] });
  });
});

describe('files that the server says it lacks', () => {
  it('go up in the same sync, though it was known to have them', async () => {
    const { note, files } = await noteWith('one');
    await synced(vault);
    blobs().clear();
    vault.server.requests = [];
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    expect(paths(isPut)).toEqual([files[0].id]);
    expect(blobs().size).toBe(1);
  });

  it('and that this device lacks too are only told', async () => {
    const attachment = await file('one');
    await getDB().delete(STORES.ATTACHMENTS, attachment.id);
    const note = await noteService.createNote('with files', [], { attachments: [attachment] });
    expect((await synced(vault)).lackingFiles).toEqual([{ noteId: note.id, attachmentIds: [attachment.id] }]);
  });

  it('are asked for again if there was no room for all of them', async () => {
    const { note, files } = await noteWith('one', 'two');
    await synced(vault);
    blobs().clear();
    await noteService.updateNote(note.id, { content: 'more' });
    let answers = 0;
    vault.server.after = async (request, response) => {
      if (!isPush(request) || ++answers > 1) return undefined;
      const missingBlobs = [files[0].id, ...Array.from({ length: 999 }, (_, n) => ID(1000 + n))];
      return json({ ...await response.json() as object, missingBlobs });
    };
    // Closed before everything was said, the note goes again
    vault.server.before = async request => isPut(request) ? json({}, 500) : undefined;
    await syncSealed(vault.account);
    expect(await getDB().get(STORES.NOTES, note.id)).toMatchObject({ needsSync: true });
    answers = 0;
    vault.server.before = undefined;
    vault.server.requests = [];
    await synced(vault);
    // The first goes before the note, as it is known to be missing by now, and the second once the answer has room for it
    expect(pushes(vault).filter(names => names.includes(`note ${note.id}`)).length).toBeGreaterThan(0);
    expect([...blobs().keys()].sort()).toEqual(files.map(({ id }) => id).sort());
    expect(await getDB().get(STORES.NOTES, note.id)).toMatchObject({ needsSync: false });
  });
});

it('a file goes up once in a sync, whatever the server says about it', async () => {
  const { files } = await noteWith('one');
  vault.server.after = async (request, response) => {
    if (!isPush(request)) return undefined;
    if (vault.server.requests.length > 40) throw new Error('round and round');
    return json({ ...await response.json() as object, missingBlobs: [files[0].id, ...Array.from({ length: 999 }, (_, n) => ID(1000 + n))] });
  };
  await synced(vault);
  expect(paths(isPut)).toEqual([files[0].id]);
  expect(await syncRepository.getSent('file')).toEqual(new Set()); // The next sync sends it again
});

describe('files that come down', () => {
  it('come after their note, and are shown where it is open', async () => {
    const attachment = await file('hello');
    await onlyThere(attachment);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: [inBody(attachment)] })));
    settings.set({ ...get(settings), syncEnabled: true });
    expect(await syncService.syncNow()).toEqual({ success: true });
    const [stored] = (await getDB().get(STORES.NOTES, ID(1)) as Note).attachments;
    expect(await contents(stored)).toBe('hello');
    expect(get(arrivedAttachments).has(stored.data)).toBe(true);
    vault.server.requests = [];
    await synced(vault);
    expect(vault.server.requests.filter(isBlobGet)).toEqual([]);
    expect(paths(isPut)).toEqual([]);
  });

  it('come for the server\'s side of a conflict too, so that both can be kept without a connection', async () => {
    const attachment = await file('hello');
    await onlyThere(attachment);
    const note = await noteService.createNote('base');
    await synced(vault);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, attachments: [inBody(attachment)], hashChain: [token('theirs'), note.contentHash!] })));
    await noteService.updateNote(note.id, { content: 'mine' });
    expect(await synced(vault)).toMatchObject({ conflictNoteIds: [note.id], arrivedFiles: [attachment.id] });
    vault.server.before = async () => { throw new TypeError('Failed to fetch'); };
    const copy = (await noteService.getNote(await resolveKeepBoth(note.id)))!;
    expect(copy.content).toBe('theirs');
    expect(await contents(copy.attachments[0])).toBe('hello');
  });

  it('that aren\'t there are asked for once, told of, and asked for again when the note comes again', async () => {
    const attachment = await file('hello');
    const stored = (await getDB().get(STORES.ATTACHMENTS, attachment.id))!;
    await getDB().delete(STORES.ATTACHMENTS, attachment.id);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: [inBody(attachment)] })));
    expect(await synced(vault)).toMatchObject({ lackingFiles: [{ noteId: ID(1), attachmentIds: [attachment.id] }] });
    expect(await synced(vault)).toMatchObject({ lackingFiles: [{ noteId: ID(1), attachmentIds: [attachment.id] }] });
    expect(paths(isBlobGet)).toHaveLength(1);

    // It arrives, and with it the note, as it was
    blobs().set(attachment.id, await sealFile(attachment.id, stored, vault.keys));
    vault.server.plant(vault.account, vault.server.held(vault.account, 'note', ID(1)) as WireItem);
    expect(await synced(vault)).toMatchObject({ lackingFiles: [], arrivedFiles: [attachment.id] });
    expect(paths(isBlobGet)).toHaveLength(2);
  });

  it('are asked for once a round, however many notes name them', async () => {
    const attachment = await file('hello');
    await getDB().delete(STORES.ATTACHMENTS, attachment.id);
    for (const n of [1, 2]) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(n), attachments: [inBody(attachment)] })));
    expect((await synced(vault)).lackingFiles).toHaveLength(2);
    expect(paths(isBlobGet)).toHaveLength(1);
  });

  it('that don\'t open are not stored, and told of', async () => {
    const [attachment, other] = [await file('hello'), await file('other')];
    await onlyThere(attachment);
    await onlyThere(other);
    blobs().set(attachment.id, blobs().get(other.id)!);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: [inBody(attachment)] })));
    const outcome = await synced(vault);
    expect(outcome.unverified).toEqual([{ kind: 'file', id: attachment.id, reason: 'sealed' }]);
    expect(await getDB().count(STORES.ATTACHMENTS)).toBe(0);
    expect((await synced(vault)).unverified).toHaveLength(1);
    expect(paths(isBlobGet)).toHaveLength(1);
  });

  describe('and one that can\'t be fetched', () => {
    /** A note with files that only the server has, some of which it answers for in its own way */
    async function badly(texts: string[], bad: string[], answer: () => Response) {
      const files: Attachment[] = [];
      for (const text of texts) files.push(await file(text));
      for (const each of files) await onlyThere(each);
      vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: files.map(each => inBody(each)) })));
      const ids = bad.map(text => files[texts.indexOf(text)].id);
      vault.server.before = async request => isBlobGet(request) && ids.some(id => request.path.includes(id)) ? answer() : undefined;
      return files.map(({ id }) => id);
    }

    it('for what the server has under its id is told of, and the sync gets to the end', async () => {
      const [bad, good] = await badly(['bad', 'good'], ['bad'], () => new Response(new Uint8Array(3)));
      expect(await synced(vault)).toMatchObject({
        arrivedFiles: [good], lackingFiles: [{ noteId: ID(1), attachmentIds: [bad] }], unverified: [{ kind: 'file', id: bad, reason: 'unreadable_reply' }],
      });
      await synced(vault);
      expect(paths(isBlobGet)).toEqual([bad, good]);
    });

    it('for now doesn\'t keep the others from coming, but is why the sync ends', async () => {
      const [, good] = await badly(['bad', 'good'], ['bad'], () => json({}, 500));
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', arrivedFiles: [good] });
      vault.server.before = undefined;
      expect(await synced(vault)).toMatchObject({ lackingFiles: [], unverified: [] });
    });

    it('is not followed by all the others if the next can\'t either, and they come first the next time', async () => {
      const [one, two, three] = await badly(['one', 'two', 'three'], ['one', 'two'], () => json({}, 500));
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', arrivedFiles: [] });
      expect(paths(isBlobGet)).toEqual([one, two]);
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', arrivedFiles: [three] });
      expect(paths(isBlobGet)).toEqual([one, two, three, one, two]);
    });
  });

  it('of a note that is deleted meanwhile are not stored', async () => {
    const attachment = await file('hello');
    await onlyThere(attachment);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ attachments: [inBody(attachment)] })));
    vault.server.after = async request => {
      if (isBlobGet(request)) await noteService.permanentlyDeleteNote(ID(1));
      return undefined;
    };
    expect(await synced(vault)).toMatchObject({ arrivedFiles: [] });
    expect(await getDB().count(STORES.ATTACHMENTS)).toBe(0);
  });

  it('go with the note that another device deletes, unless another names them', async () => {
    const { note, files } = await noteWith('one', 'two');
    await noteService.createNote('other', [], { attachments: [files[1]] });
    await synced(vault);
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
    await synced(vault);
    expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([files[1].id]);
  });
});

describe('the repair of a file in vault health', () => {
  const v1 = () => vault.server.requests.filter(({ path }) => path.startsWith('/api/v1/sync'));

  it('fetches it from the sealed account of a joined device', async () => {
    const { files } = await noteWith('one');
    await synced(vault);
    await getDB().clear(STORES.ATTACHMENTS);
    expect(await repairAttachment(files[0].id)).toBe('repaired');
    expect(await contents(files[0])).toBe('one');
    expect(v1()).toEqual([]);
  });

  it('fetches one that only an old version names', async () => {
    const note = await noteService.createNote('other');
    const old = await file('old');
    await onlyThere(old);
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(3), noteId: note.id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [old], reason: 'sync', contentHash: token('v') } as NoteVersion);
    expect(await repairAttachment(old.id)).toBe('repaired');
    expect(await contents(old)).toBe('old');
  });

  it('says so if it isn\'t there, or isn\'t that file', async () => {
    const { files } = await noteWith('one', 'two');
    await synced(vault);
    await getDB().clear(STORES.ATTACHMENTS);
    blobs().set(files[0].id, blobs().get(files[1].id)!);
    expect(await repairAttachment(files[0].id)).toBe('failed');
    blobs().delete(files[0].id);
    expect(await repairAttachment(files[0].id)).toBe('not-on-server');
    expect(await getDB().count(STORES.ATTACHMENTS)).toBe(0);
    expect(v1()).toEqual([]);
    expect(get(serverMissingAttachments)).toEqual([]);
  });
});
