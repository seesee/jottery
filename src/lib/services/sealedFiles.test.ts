/** The files of a sealed sync: up before what names them, down after it, one at a time, and what becomes of those that don't make it */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import type { WireItem } from '../../test/sealedAcceptance';
import {
  closeVault, DAY, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, runOf, saveTwice, sealed, sealedDeletion, serverBody, synced, textsOnServer, token,
  type JoinedVault,
} from '../../test/sealedVault';
import { getSent, putSealed } from '../../test/sealedRecords';
import { arrivedAttachments, settings } from '../stores/appStore';
import type { Attachment, ExportData, Note, NoteVersion } from '../types';
import { attachmentService } from './attachmentService';
import { resolveKeepBoth, resolveKeepMine, resolveKeepServer } from './conflictService';
import { getDB, STORES } from './db';
import { importNotes } from './exportService';
import { noteService } from './noteService';
import { bodyOfNote, sealFile } from './sealedItems';
import { push } from './sealedPush';
import { syncSealed } from './sealedSync';
import { lostUploadsKey, sentKey, syncRepository } from './syncRepository';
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
const noteOf = async (id: string): Promise<Note> => (await getDB().get(STORES.NOTES, id))!;
/** Import other contents over these notes, each with a file */
const importOver = (notes: Note[]) => importNotes({
  version: '1.0', exportDate: NOW,
  notes: notes.map(({ id }) => ({ id, createdAt: NOW, modifiedAt: NOW, content: 'imported', tags: [], pinned: false, attachments: [{ filename: 'brought.txt', mimeType: 'text/plain', size: 7, data: btoa('brought') }] })),
} as unknown as ExportData, 'replace');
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

  /** A note with a file, in a conflict with what the server is said to have, and with a version that has another file */
  async function inConflict(theirs: object): Promise<Attachment> {
    const { note } = await noteWith('the note\'s');
    const attachment = await file('the version\'s');
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(4), noteId: note.id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [attachment], reason: 'sync', contentHash: token('v') } as NoteVersion);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id })));
    await getDB().put(STORES.SYNC_METADATA, { noteId: note.id, lastSyncStatus: 'conflict', conflictData: { noteId: note.id, serverContentHash: token('theirs'), detectedAt: NOW, ...theirs } } as never, `note:${note.id}`);
    return attachment;
  }

  it('go before a version of a note that waits in a conflict, whose own don\'t', async () => {
    const attachment = await inConflict({ serverCreatedAt: EARLIER });
    const run = await runOf(vault);
    await push(run);
    expect(paths(isPut)).toEqual([attachment.id]);
    expect(vault.server.requests.filter(request => isPut(request) || isPush(request)).map(({ method }) => method)).toEqual(['PUT', 'POST']);
    expect(vault.server.held(vault.account, 'version', ID(4))).toBeDefined();
  });

  it('are not sent for a version that isn\'t, as the other side of the conflict is a deletion', async () => {
    await inConflict({ serverCreatedAt: EARLIER, serverDeletedAt: NOW });
    await push(await runOf(vault));
    expect(paths(isPut)).toEqual([]);
    expect(vault.server.held(vault.account, 'version', ID(4))).toBeUndefined();
  });

  it('and that the server doesn\'t take don\'t stop such a version', async () => {
    const attachment = await inConflict({ serverCreatedAt: EARLIER });
    vault.server.before = async request => isPut(request) ? json({}, 413) : undefined;
    await push(await runOf(vault));
    expect(vault.server.held(vault.account, 'version', ID(4))).toBeDefined();
    expect(await syncRepository.getHeldBack()).toMatchObject([{ kind: 'file', id: attachment.id, reason: 'too_large' }]);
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
    expect(await getSent('file')).toEqual(new Set());
    vault.server.after = undefined;
    vault.server.requests = [];
    await synced(vault);
    expect(paths(isPut)).toEqual([files[0].id]);
    expect(await getSent('file')).toEqual(new Set([files[0].id]));
  });
});

describe('a file that only this device holds, of a note that another device has sent just the same', () => {
  /** The server gets the same note from another device, which has no such file */
  async function sentAlike(note: Note, name = 'alike'): Promise<void> {
    vault.server.plant(vault.account, await sealed(vault.keys, { ...await bodyOfNote(note, vault.keys), modifiedAt: EARLIER, contentHash: token(name), parentHash: undefined, hashChain: [token(name)] }));
  }
  const asConflict = async ({ id }: Note) => {
    await getDB().put(STORES.SYNC_METADATA, { noteId: id, lastSyncStatus: 'conflict', conflictData: { noteId: id, serverContentHash: token('x'), serverCreatedAt: EARLIER, detectedAt: NOW } } as never, `note:${id}`);
  };

  it.each<[string, (note: Note, file: Attachment) => Promise<void>]>([
    ['as it was never sent', async () => {}],
    ['as the server has removed since what it once had', async (_note, { id }) => putSealed({ [sentKey('file', id)]: { sent: true } })],
    ['as the note waited in a conflict until then', async note => asConflict(note)],
    ['as the note waited in a conflict, for which the server had removed it', async (note, { id }) => { await asConflict(note); await putSealed({ [sentKey('file', id)]: { sent: true } }); }],
  ])('goes up in the same sync, and stays here: %s', async (_why, arrange) => {
    const { note, files: [only] } = await noteWith('only here');
    await arrange(note, only);
    await sentAlike(note);
    await synced(vault);
    expect([...blobs().keys()]).toEqual([only.id]);
    expect(paths(isPut)).toEqual([only.id]); // and once
    expect(await noteOf(note.id)).toMatchObject({ contentHash: token('alike'), needsSync: false });
    expect(await contents(only)).toBe('only here');
    vault.server.requests = [];
    await synced(vault);
    expect(paths(isPut)).toEqual([]);
  });

  it('isn\'t removed here with the note\'s own change to it, before the server has it', async () => {
    const { note, files: [only] } = await noteWith('only here');
    await putSealed({ [sentKey('file', only.id)]: { sent: true } });
    await sentAlike(note);
    // It doesn't get through, and meanwhile another device takes the file out of the note
    vault.server.before = async request => isPut(request) ? json({}, 502) : undefined;
    await syncSealed(vault.account);
    vault.server.plant(vault.account, await sealed(vault.keys, { ...await bodyOfNote({ ...note, attachments: [] }, vault.keys), contentHash: token('without'), parentHash: token('alike'), hashChain: [token('without'), token('alike')] }));
    await syncSealed(vault.account);
    expect((await noteOf(note.id)).attachments).toEqual([]);
    expect(await contents(only)).toBe('only here');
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

  it.each([503, 500])('for want of room is still what the outcome says if the pull then ends with a %i, but not if the device is revoked', async status => {
    await noteWith('one');
    vault.server.before = async request => isPut(request) ? json({ code: 'storage_quota_exceeded' }, 507)
      : request.path === '/api/v2/sync/pull' ? json({}, status) : undefined;
    const outcome = await syncSealed(vault.account);
    expect(outcome.stopped).toBe('overQuota');
    expect(outcome.hasPulled).toBeUndefined();
    await noteWith('two');
    vault.server.after = async request => {
      if (isPut(request)) vault.server.revoke(vault.account);
      return undefined;
    };
    expect((await syncSealed(vault.account)).stopped).toBe('revoked');
  });

  it('for want of room is held back for a day, with that as the reason, and the notes go without it', async () => {
    const gone = await noteService.createNote('gone');
    await synced(vault);
    vault.server.requests = [];
    await noteService.permanentlyDeleteNote(gone.id);
    const { note, files } = await noteWith('one', 'two');
    vault.server.before = async request => isPut(request) ? json({ code: 'storage_quota_exceeded' }, 507) : undefined;
    const outcome = await syncSealed(vault.account);
    expect(outcome).toMatchObject({
      stopped: 'overQuota', hasPulled: true, pushed: 2, heldBack: [{ kind: 'file', id: files[0].id, reason: 'storage_quota_exceeded', at: NOW }],
    });
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
    // The deletion first, as it may make room, and by itself. Then one file, as the next would find no room either
    expect(vault.server.requests.filter(request => isPut(request) || isPush(request)).map(({ method }) => method)).toEqual(['POST', 'PUT', 'POST']);

    vault.server.requests = [];
    await syncSealed(vault.account);
    expect(paths(isPut)).toEqual([files[1].id]);
    vault.server.requests = [];
    expect((await synced(vault)).heldBack.map(({ id }) => id).sort()).toEqual(files.map(({ id }) => id).sort());
    expect(paths(isPut)).toEqual([]);
    later(DAY);
    vault.server.before = undefined;
    expect((await synced(vault)).heldBack).toEqual([]);
    expect(blobs().size).toBe(2);
  });
});

describe('a file whose upload ends without an answer about it', () => {
  type Bad = [string, () => Promise<Response>, string];
  const LOST: Bad = ['a lost connection', async () => { throw new TypeError('Failed to fetch'); }, 'offline'];
  const FAILED: Bad = ['a 502', async () => json({}, 502), 'serverError'];
  const lose = (ids: string[], answer = LOST[1]) => {
    vault.server.before = async request => isPut(request) && ids.some(id => request.path.endsWith(id)) ? answer() : undefined;
  };
  const lost = async (id: string) => (await getDB().get(STORES.SEALED_SYNC, lostUploadsKey(id)) as { lost: number } | undefined)?.lost;
  const fromElsewhere = async () => vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));

  it.each([LOST, FAILED])('(%s) is left for this sync, and everything else goes on, which says why it isn\'t all', async (_what, answer, stopped) => {
    const { note, files } = await noteWith('huge', 'small');
    await fromElsewhere();
    lose([files[0].id], answer);
    expect(await syncSealed(vault.account)).toMatchObject({ stopped, hasPulled: true, pushed: 1, changedNoteIds: [ID(1)], heldBack: [] });
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
    expect(paths(isPut)).toEqual(files.map(({ id }) => id)); // Though the answer to the push names the first again
    vault.server.before = undefined;
    vault.server.requests = [];
    await synced(vault);
    expect(paths(isPut)).toEqual([files[0].id]);
  });

  it.each([LOST, FAILED])('(%s) three times in a row is held back like one that is too large', async (_what, answer) => {
    const { files } = await noteWith('huge');
    lose([files[0].id], answer);
    await syncSealed(vault.account);
    await syncSealed(vault.account);
    expect(await lost(files[0].id)).toBe(2);
    const { heldBack } = await syncSealed(vault.account);
    expect(heldBack).toEqual([{ kind: 'file', id: files[0].id, reason: expect.any(String), at: NOW }]);
    expect(await lost(files[0].id)).toBeUndefined();
    vault.server.requests = [];
    await synced(vault);
    expect(paths(isPut)).toEqual([]);

    // A day later it has three tries again
    later(DAY);
    await syncSealed(vault.account);
    expect(await lost(files[0].id)).toBe(1);
  });

  it.each([[507, 1], [500, undefined], [503, undefined], [429, undefined]])('counts if the items are then answered with a %i or not: %s', async (status, expected) => {
    const { files } = await noteWith('huge');
    vault.server.before = async request => {
      if (isPut(request)) throw new TypeError('Failed to fetch');
      if (isPush(request)) return json(status === 507 ? { code: 'storage_quota_exceeded' } : {}, status);
      return request.path === '/api/v2/sync/pull' ? json({}, 500) : undefined;
    };
    await syncSealed(vault.account);
    expect(await lost(files[0].id)).toBe(expected);
  });

  it('ends the files after two of them in a row, for the whole sync, and only the notes go on', async () => {
    const { note, files } = await noteWith('one', 'two', 'three');
    lose(files.map(({ id }) => id));
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'offline', pushed: 1 });
    expect(paths(isPut)).toEqual([files[0].id, files[1].id]);
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
  });

  it('doesn\'t end the files if one between two goes up', async () => {
    const { files } = await noteWith('one', 'two', 'three', 'four');
    lose([files[0].id, files[2].id]);
    await syncSealed(vault.account);
    expect([...blobs().keys()]).toEqual([files[1].id, files[3].id]);
  });

  it('counts only if a later request gets through: or it was the line, not the file', async () => {
    const { files } = await noteWith('huge');
    let isGone = false;
    vault.server.before = async request => {
      isGone ||= isPut(request);
      if (isGone) throw new TypeError('Failed to fetch');
      return undefined;
    };
    for (let n = 0; n < 5; n++) {
      isGone = false;
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'offline', heldBack: [] });
    }
    expect(await lost(files[0].id)).toBeUndefined();
  });

  it.each<[string, (request: FakeRequest) => Response | undefined]>([
    ['another file goes up', () => undefined],
    ['another file is refused', request => isPut(request) ? json({}, 413) : undefined],
    ['only the push gets through', request => { if (isPut(request)) throw new TypeError('Failed to fetch'); return undefined; }],
  ])('counts if %s, whatever comes after', async (_what, answer) => {
    const { files } = await noteWith('huge', 'small');
    let isGone = false;
    vault.server.before = async request => {
      if (isGone || request.path.endsWith(files[0].id)) throw new TypeError('Failed to fetch');
      const reply = answer(request);
      isGone = _what.startsWith('another') ? isPut(request) : isPush(request);
      return reply;
    };
    await syncSealed(vault.account);
    expect(await lost(files[0].id)).toBe(1);
  });

  it('starts again once it goes up', async () => {
    const { files } = await noteWith('huge');
    lose([files[0].id]);
    await syncSealed(vault.account);
    vault.server.before = undefined;
    await synced(vault);
    expect(await lost(files[0].id)).toBeUndefined();
  });

  it('as the server is busy counts for nothing, and ends the files only', async () => {
    const { note, files } = await noteWith('one', 'two');
    await fromElsewhere();
    vault.server.before = async request => isPut(request) ? new Response('{}', { status: 503, headers: { 'Retry-After': '9' } }) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'busy', retryAfterSeconds: 9, hasPulled: true, pushed: 1, changedNoteIds: [ID(1)] });
    expect(paths(isPut)).toEqual([files[0].id]);
    expect(await lost(files[0].id)).toBeUndefined();
    expect(vault.server.held(vault.account, 'note', note.id)).toBeDefined();
  });

  it.each<[string, () => Promise<Response>, string]>([
    ['the device was revoked', async () => json({}, 401), 'revoked'],
    ['the account is disabled', async () => json({}, 403), 'disabled'],
    ['the vault is another', async () => json({ code: 'vault_changed' }, 409), 'moving'],
  ])('ends the sync there if %s', async (_what, answer, stopped) => {
    await noteWith('one');
    vault.server.before = async request => isPut(request) || (stopped !== 'moving' && request.path === '/api/v1/sync/status') ? answer() : undefined;
    const outcome = await syncSealed(vault.account);
    expect(outcome.stopped).toBe(stopped);
    expect(outcome.hasPulled).toBeUndefined();
    expect(paths(isPush)).toEqual([]);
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
    vault.server.before = async request => isPut(request) ? json({}, 403) : undefined;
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

  it('and what was saved meanwhile goes up in the same sync', async () => {
    const { note, files } = await noteWith('one', 'two');
    await synced(vault);
    blobs().clear();
    await noteService.updateNote(note.id, { content: 'more' });
    let answers = 0;
    vault.server.after = async (request, response) => {
      if (isPut(request) && answers === 1) await saveTwice(note.id);
      if (!isPush(request) || ++answers > 1) return undefined;
      return json({ ...await response.json() as object, missingBlobs: [files[0].id, ...Array.from({ length: 999 }, (_, n) => ID(1000 + n))] });
    };
    await synced(vault);
    expect((await serverBody(vault, 'note', note.id))!.content).toBe('newer');
    expect(await textsOnServer(vault, note.id)).toContain('older');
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
  expect(await getSent('file')).toEqual(new Set()); // The next sync sends it again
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

  it('are not asked for where a conflict is over and only its data was left behind', async () => {
    const note = await noteService.createNote('mine');
    await synced(vault);
    await getDB().put(STORES.SYNC_METADATA, {
      noteId: note.id, lastSyncStatus: 'synced', conflictData: { noteId: note.id, serverContentHash: token('x'), detectedAt: NOW, serverAttachments: [inBody({ id: ID(60) })] },
    } as never, `note:${note.id}`);
    expect((await synced(vault)).lackingFiles).toEqual([]);
    expect(paths(isBlobGet)).toEqual([]);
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

    it('for now keeps neither the others from coming nor the sync from its end, which says why', async () => {
      const [bad, good] = await badly(['bad', 'good'], ['bad'], () => json({}, 500));
      const mine = await noteService.createNote('mine');
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true, arrivedFiles: [good], lackingFiles: [] });
      expect(vault.server.held(vault.account, 'note', mine.id)).toBeDefined();
      vault.server.before = undefined;
      expect(await synced(vault)).toMatchObject({ lackingFiles: [], unverified: [], arrivedFiles: [bad] });
    });

    it('doesn\'t end the rounds, and isn\'t asked for in each', async () => {
      const [bad] = await badly(['bad'], ['bad'], () => { throw new TypeError('Failed to fetch'); });
      const note = await noteService.createNote('base');
      vault.server.after = async request => {
        if (isPush(request)) {
          vault.server.after = undefined;
          await noteService.updateNote(note.id, { content: 'typed since' });
        }
        return undefined;
      };
      await noteService.updateNote(note.id, { content: 'more' });
      vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone')]));
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'offline', hasPulled: true });
      expect(await getDB().get(STORES.NOTES, note.id)).toMatchObject({ needsSync: false });
      expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(false);
      expect(paths(isBlobGet)).toEqual([bad]);
    });

    it('is not followed by all the others if the next can\'t either, and they come first the next time', async () => {
      const [one, two, three] = await badly(['one', 'two', 'three'], ['one', 'two'], () => json({}, 500));
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', arrivedFiles: [] });
      expect(paths(isBlobGet)).toEqual([one, two]);
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', arrivedFiles: [three] });
      expect(paths(isBlobGet)).toEqual([one, two, three, one, two]);
    });

    it('as the server is busy ends the fetching at once', async () => {
      const [one] = await badly(['one', 'two'], ['one', 'two'], () => json({}, 429));
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'busy', hasPulled: true });
      expect(paths(isBlobGet)).toEqual([one]);
    });

    it('as the device was revoked ends the sync', async () => {
      const [one] = await badly(['one', 'two'], ['one', 'two'], () => json({}, 403));
      expect((await syncSealed(vault.account)).stopped).toBe('disabled');
      expect(paths(isBlobGet)).toEqual([one]);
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

  describe('and that another device takes out of its note', () => {
    const isHere = async (...files: Attachment[]) => Promise.all(files.map(async ({ id }) => await getDB().getKey(STORES.ATTACHMENTS, id) !== undefined));
    /** The note as another device leaves it, with only these files */
    const leftWith = async (note: Note, files: Attachment[]) =>
      vault.server.plant(vault.account, await sealed(vault.keys, noteBody({
        id: note.id, content: 'with files', attachments: files.map(each => inBody(each)), hashChain: [token('theirs'), (await getDB().get(STORES.NOTES, note.id))!.contentHash!],
      })));

    it('go here too, unless something else names them', async () => {
      const { note, files: [taken, kept, shared, old] } = await noteWith('taken', 'kept', 'shared', 'old');
      await noteService.createNote('another', [], { attachments: [shared] });
      await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(4), noteId: note.id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('x'), tags: [], attachments: [old], reason: 'sync' } as NoteVersion);
      await synced(vault);
      await leftWith(note, [kept]);
      await synced(vault);
      expect(await isHere(taken, kept, shared, old)).toEqual([false, true, true, true]);
    });

    it('stay if the server never took them, as this can be the only copy', async () => {
      vault.server.uploadLimit = 10;
      const { note, files: [taken] } = await noteWith('taken');
      await synced(vault);
      expect(blobs().has(taken.id)).toBe(false);
      await leftWith(note, []);
      await synced(vault);
      expect(await isHere(taken)).toEqual([true]);
    });

    it('stay if the sync ends before it has everything', async () => {
      const { note, files: [taken] } = await noteWith('taken');
      await synced(vault);
      await leftWith(note, []);
      let pulls = 0;
      vault.server.after = async ({ path }, response) => {
        if (path !== '/api/v2/sync/pull') return undefined;
        if (++pulls > 1) throw new TypeError('Failed to fetch');
        return json({ ...await response.json(), hasMore: true, remaining: 1 });
      };
      const outcome = await syncSealed(vault.account);
      expect(outcome.changedNoteIds).toEqual([note.id]);
      expect(outcome.hasPulled).toBeFalsy();
      expect(await isHere(taken)).toEqual([true]);
    });
  });

  it.each([['mine', resolveKeepMine], ['the deletion', resolveKeepServer]])('for the server\'s side of a conflict go when that was deleted since, and %s is kept', async (_, settle) => {
    const { note, files: [own] } = await noteWith('own');
    await synced(vault);
    const attachment = await file('theirs');
    await onlyThere(attachment);
    const chain = [token('theirs'), note.contentHash!];
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, content: 'with files', attachments: [inBody(own), inBody(attachment)], hashChain: chain })));
    await noteService.updateNote(note.id, { content: 'mine' });
    expect((await synced(vault)).conflictNoteIds).toEqual([note.id]);
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), ...chain]));
    await synced(vault);
    await settle(note.id);
    expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([own.id]);
  });

  it('that were copied to keep both go again if another of them can\'t be fetched', async () => {
    const note = await noteService.createNote('base');
    await synced(vault);
    const [here, there] = [await file('here'), await file('there')];
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, attachments: [inBody(here), inBody(there)], hashChain: [token('theirs'), note.contentHash!] })));
    await noteService.updateNote(note.id, { content: 'mine' });
    await synced(vault);
    await getDB().delete(STORES.ATTACHMENTS, there.id);
    vault.server.before = async () => { throw new TypeError('Failed to fetch'); };
    await expect(resolveKeepBoth(note.id)).rejects.toThrow('could not be fetched');
    expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([here.id]);
  });

  it('for the server\'s side of a conflict go with the note when that is deleted for good', async () => {
    const note = await noteService.createNote('base');
    await synced(vault);
    const attachment = await file('theirs');
    await onlyThere(attachment);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, attachments: [inBody(attachment)], hashChain: [token('theirs'), note.contentHash!] })));
    await noteService.updateNote(note.id, { content: 'mine' });
    expect((await synced(vault)).conflictNoteIds).toEqual([note.id]);
    await noteService.permanentlyDeleteNote(note.id);
    expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([]);
  });

  it('of a note stay when an import replaces it, as its history names them, and go once nothing does', async () => {
    const { note, files } = await noteWith('taken', 'other');
    const own = files.map(({ id }) => id);
    await importOver([note]);
    const [first] = (await noteOf(note.id)).attachments;
    expect((await getDB().getAllKeys(STORES.ATTACHMENTS)).sort()).toEqual([...own, first.id].sort());

    // The same again: history has the first one, and needs nothing of the second, whose file was another copy
    await importOver([note]);
    const [second] = (await noteOf(note.id)).attachments;
    await importOver([note]);
    const [third] = (await noteOf(note.id)).attachments;
    expect(new Set([first.id, second.id, third.id]).size).toBe(3);
    expect((await getDB().getAllKeys(STORES.ATTACHMENTS)).sort()).toEqual([...own, first.id, third.id].sort());
  });

  it('of all notes that an import replaces are looked for once, at its end', async () => {
    const all = [await noteWith('one'), await noteWith('two'), await noteWith('three')];
    const notes = all.map(({ note }) => note);
    const idsNow = () => Promise.all(notes.map(async ({ id }) => (await noteOf(id)).attachments[0].id));
    await importOver(notes);
    const firsts = await idsNow();
    await importOver(notes);
    const reads = vi.spyOn(IDBObjectStore.prototype, 'getAll');
    await importOver(notes);
    expect((reads.mock.contexts as IDBObjectStore[]).filter(store => store.name === STORES.NOTES && store.transaction.mode === 'readwrite')).toHaveLength(1);
    const own = all.flatMap(({ files }) => files.map(({ id }) => id));
    expect((await getDB().getAllKeys(STORES.ATTACHMENTS)).sort()).toEqual([...own, ...firsts, ...await idsNow()].sort());
  });

  it('for the server\'s side of a conflict go when both are kept, as the copy has files of its own', async () => {
    const { note, files: [taken] } = await noteWith('both');
    await synced(vault);
    const attachment = await file('theirs');
    await onlyThere(attachment);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({
      id: note.id, attachments: [inBody(attachment), inBody(taken)], hashChain: [token('theirs'), note.contentHash!],
    })));
    await noteService.updateNote(note.id, { content: 'mine' });
    await synced(vault);
    const copy = (await noteService.getNote(await resolveKeepBoth(note.id)))!;
    expect(await Promise.all(copy.attachments.map(contents))).toEqual(['theirs', 'both']);
    expect((await getDB().getAllKeys(STORES.ATTACHMENTS)).sort()).toEqual([taken.id, ...copy.attachments.map(({ id }) => id)].sort());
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
