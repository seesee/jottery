/** What goes up in a sealed sync, and what becomes of it here, whatever the server answers and whatever is changed meanwhile */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import type { WireItem } from '../../test/sealedAcceptance';
import {
  closeVault, DAY, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, saveTwice, searchBody, sealed, sealedDeletion, serverBody, synced, textsOnServer,
  token, versionBody, type JoinedVault,
} from '../../test/sealedVault';
import { getSent } from '../../test/sealedRecords';
import type { DeletionRecord, Note, NoteVersion, SavedSearch } from '../types';
import { attachmentService } from './attachmentService';
import { getConflictInfo, raiseConflictWithStoredNote } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { syncSealed } from './sealedSync';
import { isInConflict, syncRepository } from './syncRepository';
import { requireMasterKey } from './keyManager';

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
});

const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const stateOf = (id: string) => syncRepository.getNoteSyncMetadata(id);
const deletionOf = (id: string): Promise<DeletionRecord | undefined> => getDB().get(STORES.DELETIONS, id);
const textOf = async (id: string) => (await noteService.getNote(id))?.content;
const versionsOf = async (noteId: string): Promise<NoteVersion[]> => getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', noteId);
const isPush = ({ path }: FakeRequest) => path === '/api/v2/sync/push';
const itemsOf = ({ body }: FakeRequest) => (body as { items: WireItem[] }).items;
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const later = (ms: number) => vi.setSystemTime(new Date(Date.now() + ms));

/** Do something once, as the first push has reached the server and before its answer is read */
function afterPush(act: () => unknown): void {
  let isDone = false;
  vault.server.after = async request => {
    if (!isPush(request) || isDone) return undefined;
    isDone = true;
    await act();
    return undefined;
  };
}

/** A note of this device's that the server has too */
async function sharedNote(content = 'shared', tags: string[] = []): Promise<Note> {
  const note = await noteService.createNote(content, tags);
  await synced(vault);
  vault.server.requests = [];
  return (await noteOf(note.id))!;
}

/** What another device made of the server's note */
async function changedElsewhere(id: string, over: Parameters<typeof noteBody>[0] = {}): Promise<void> {
  const head = await serverBody(vault, 'note', id);
  vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ ...head, content: 'theirs', ...over, hashChain: over.hashChain ?? [token('theirs'), ...head!.hashChain] })));
}

async function addVersion(over: Partial<NoteVersion> & Pick<NoteVersion, 'versionKey' | 'noteId'>): Promise<NoteVersion> {
  const version = {
    version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt('as it was'), tags: [], attachments: [], reason: 'sync', contentHash: token('was'), ...over,
  } as NoteVersion;
  await getDB().put(STORES.NOTE_VERSIONS, version);
  return version;
}

describe('what goes up', () => {
  it('is each new note and search, once', async () => {
    const note = await noteService.createNote('mine', ['Work']);
    const search = await savedSearches.create('Work', '#work');
    expect(await synced(vault)).toMatchObject({ pushed: 2 });
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'mine', tags: ['Work'], contentHash: note.contentHash });
    expect(await serverBody(vault, 'search', search.id)).toMatchObject({ name: 'Work', query: '#work' });
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false, serverHash: note.contentHash, syncedAt: NOW });
    expect(await stateOf(note.id)).toMatchObject({ lastSyncStatus: 'synced' });

    vault.server.requests = [];
    expect(await synced(vault)).toMatchObject({ pushed: 0 });
    expect(pushes(vault)).toEqual([]);
  });

  it('is a change on top of what the server has', async () => {
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'more' });
    expect(await synced(vault)).toMatchObject({ pushed: 2, conflictNoteIds: [] });
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'more', parentHash: note.contentHash });
  });

  it('is deletions by themselves, then notes each with its versions, then searches', async () => {
    const [gone, kept] = [await sharedNote('gone'), await sharedNote('kept')];
    const old = await savedSearches.create('old', 'x');
    await synced(vault);
    vault.server.requests = [];

    await noteService.permanentlyDeleteNote(gone.id);
    await savedSearches.permanentDelete(old.id);
    await noteService.updateNote(kept.id, { content: 'changed' });
    const search = await savedSearches.create('new', 'y');
    const [version] = await versionsOf(kept.id);
    await synced(vault);
    const [first, second, third, ...rest] = pushes(vault);
    expect(first.sort()).toEqual([`-note ${gone.id}`, `-search ${old.id}`].sort());
    expect(second).toEqual([`note ${kept.id}`, `version ${version.versionKey}`]);
    expect(third).toEqual([`search ${search.id}`]);
    expect(rest).toEqual([]);
    expect(await deletionOf(gone.id)).toMatchObject({ synced: true });
  });

  it('is nothing of a note that was made and deleted before any sync, but its deletion', async () => {
    const note = await noteService.createNote('mine');
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    expect(pushes(vault)).toEqual([[`-note ${note.id}`]]);
  });

  it('is split so that no request is over the limit of a server', async () => {
    const big = 'x'.repeat(1_500_000);
    for (let n = 0; n < 4; n++) await noteService.createNote(big);
    await synced(vault);
    expect(pushes(vault).map(({ length }) => length)).toEqual([2, 2]);
  }, 30_000);

  it('is read and sealed only when its turn comes', async () => {
    const big = 'x'.repeat(1_500_000);
    for (let n = 0; n < 4; n++) await noteService.createNote(big, [], { id: ID(n + 1) });
    afterPush(() => noteService.updateNote(ID(4), { content: 'changed before its turn' }));
    await synced(vault);
    expect(await serverBody(vault, 'note', ID(4))).toMatchObject({ content: 'changed before its turn' });
    expect(await noteOf(ID(4))).toMatchObject({ needsSync: false });
  });
});

describe('versions', () => {
  it('go by their own mark, so a clean note\'s are sent too', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: ID(30), noteId: note.id });
    await synced(vault);
    expect(pushes(vault)).toEqual([[`version ${ID(30)}`]]);
    expect(await serverBody<'version'>(vault, 'version', ID(30))).toMatchObject({ content: 'as it was', noteId: note.id });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('that are only for this device never go', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: `${note.id}:local:${ID(31)}`, noteId: note.id });
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    expect(pushes(vault).flat().filter(name => name.includes(':local:'))).toEqual([]);
  });

  it('of a note that the server doesn\'t have wait for the note', async () => {
    const note = await noteService.createNote('mine');
    await addVersion({ versionKey: ID(30), noteId: note.id });
    vault.server.isBad = item => item.kind === 'note';
    await savedSearches.create('Work', '#work'); // Something that the server does take
    await syncSealed(vault.account);
    // Sent along, and skipped there: that is no mark
    expect(await getSent('version')).toEqual(new Set());

    vault.server.requests = [];
    await syncSealed(vault.account);
    expect(pushes(vault).flat()).not.toContain(`version ${ID(30)}`);

    vault.server.isBad = () => false;
    later(DAY);
    await synced(vault);
    expect(await getSent('version')).toEqual(new Set([ID(30)]));
  });

  it('from before there were tokens get theirs once they are sent', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: `${note.id}:1`, noteId: note.id, contentHash: undefined });
    await synced(vault);
    const sent = await serverBody<'version'>(vault, 'version', `${note.id}:1`);
    expect(sent?.contentHash).toMatch(/^[\w-]{22}$/);
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('under an id that another device took are known for that by the answer alone', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: ID(30), noteId: note.id });
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ versionKey: ID(30), noteId: note.id, contentHash: token('another') })));
    vault.server.before = async ({ path }) => path === '/api/v2/sync/pull' ? json({}, 500) : undefined;
    await syncSealed(vault.account);
    const [own] = await versionsOf(note.id);
    expect(own).toMatchObject({ contentHash: token('was') });
    expect(own.versionKey).not.toBe(ID(30));
    expect(await getSent('version')).toEqual(new Set());
  });

  it('under an id that another device took go up under a new one', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: `${note.id}:1`, noteId: note.id });
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ versionKey: `${note.id}:1`, noteId: note.id, content: 'another', contentHash: token('another') })));
    await syncSealed(vault.account);
    // Both in the same sync

    const versions = await versionsOf(note.id);
    const text = async ({ content }: NoteVersion) => cryptoService.decryptText(JSON.parse(content), requireMasterKey());
    expect(await Promise.all(versions.map(text)).then(all => all.sort())).toEqual(['another', 'as it was']);
    const own = versions.find(({ contentHash }) => contentHash === token('was'))!;
    expect(own.versionKey).toMatch(/^[0-9a-f-]{36}$/);
    expect(await serverBody<'version'>(vault, 'version', own.versionKey)).toMatchObject({ content: 'as it was' });
    expect(await serverBody<'version'>(vault, 'version', `${note.id}:1`)).toMatchObject({ content: 'another' });
  });
});

describe('a note that is changed while it goes up', () => {
  it('is accepted as it was sent, and its change follows', async () => {
    const note = await noteService.createNote('mine');
    afterPush(() => noteService.updateNote(note.id, { content: 'typed since' }));
    await syncSealed(vault.account);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true, serverHash: note.contentHash, onlyBinned: false });
    expect(isInConflict(await stateOf(note.id))).toBe(false);
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'typed since', parentHash: note.contentHash });
  });

  it.each<[string, (id: string) => Promise<unknown>, boolean]>([
    ['only binned', id => noteService.deleteNote(id), true],
    ['binned and typed in', async id => { await noteService.updateNote(id, { content: 'typed' }); await noteService.deleteNote(id); }, false],
  ])('and %s, is known for that', async (_what, act, onlyBinned) => {
    const note = await noteService.createNote('mine');
    afterPush(() => act(note.id));
    await syncSealed(vault.account);
    expect(await noteOf(note.id)).toMatchObject({ deleted: true, needsSync: true, serverHash: note.contentHash, onlyBinned });
  });

  it('is known as only binned though an earlier, unsent change was accepted with it', async () => {
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'more' });
    afterPush(() => noteService.deleteNote(note.id));
    await syncSealed(vault.account);
    expect(await noteOf(note.id)).toMatchObject({ onlyBinned: true });
  });

  it('and deleted for good, is deleted there too', async () => {
    const note = await noteService.createNote('mine');
    afterPush(() => noteService.permanentlyDeleteNote(note.id));
    await syncSealed(vault.account);
    expect(await deletionOf(note.id)).toMatchObject({ synced: false, acceptedToken: note.contentHash });
    expect(await noteOf(note.id)).toBeUndefined();
    await synced(vault);
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
  });

  it('keeps a conflict that the editor raised meanwhile, with what the server has now', async () => {
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'the other tab\'s' });
    const pushed = (await noteOf(note.id))!.contentHash;
    afterPush(async () => {
      await raiseConflictWithStoredNote(note.id);
      await noteService.updateNote(note.id, { content: 'this tab\'s' });
    });
    await syncSealed(vault.account);
    expect(await textOf(note.id)).toBe('this tab\'s');
    expect(isInConflict(await stateOf(note.id))).toBe(true);
    expect((await stateOf(note.id))?.conflictData).toMatchObject({ serverContentHash: pushed });
    expect((await stateOf(note.id))?.conflictData).not.toHaveProperty('serverAcceptedHash');
  });
});

it('a conflict with what another tab saved after the push is known to follow what was pushed', async () => {
  const note = await sharedNote();
  await noteService.updateNote(note.id, { content: 'pushed' });
  const pushed = (await noteOf(note.id))!.contentHash;
  afterPush(async () => {
    await noteService.updateNote(note.id, { content: 'the other tab\'s' });
    await raiseConflictWithStoredNote(note.id);
    await noteService.updateNote(note.id, { content: 'this tab\'s' });
  });
  await synced(vault);
  expect(isInConflict(await stateOf(note.id))).toBe(true);
  expect((await stateOf(note.id))?.conflictData).toMatchObject({ serverAcceptedHash: pushed });
});

it('text that the editor is about to save over stays in the history, if a sync comes in between', async () => {
  const note = await sharedNote();
  await noteService.updateNote(note.id, { content: 'the other tab\'s' });
  const pushed = (await noteOf(note.id))!.contentHash;
  afterPush(() => raiseConflictWithStoredNote(note.id));
  await synced(vault);
  expect((await versionsOf(note.id)).map(({ contentHash }) => contentHash)).toContain(pushed);
});

describe('a deletion that goes up', () => {
  it('counts for a note that an import brought back meanwhile, which follows on top of it', async () => {
    const note = await sharedNote();
    await noteService.permanentlyDeleteNote(note.id);
    const sent = (await deletionOf(note.id))!;
    afterPush(() => noteService.createNote('back', [], { id: note.id }));
    await syncSealed(vault.account);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true });
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'back' });
    expect((await serverBody(vault, 'note', note.id))!.hashChain).toContain(sent.token);
    expect(await textOf(note.id)).toBe('back');
  });

  it('of a search goes the same way', async () => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    await savedSearches.permanentDelete(search.id);
    await synced(vault);
    expect(vault.server.held(vault.account, 'search', search.id)?.gone).toBe(true);
    expect(await deletionOf(search.id)).toMatchObject({ kind: 'search', synced: true });
  });

  it('gives way to a change made elsewhere since', async () => {
    const note = await sharedNote();
    await changedElsewhere(note.id);
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    expect(await textOf(note.id)).toBe('theirs');
    expect(await deletionOf(note.id)).toBeUndefined();
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(false);
  });

  it('is over if another device deleted it too', async () => {
    const note = await sharedNote();
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone there'), note.contentHash!]));
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    expect(await deletionOf(note.id)).toMatchObject({ synced: true, token: token('gone there') });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('goes again on top of a state of its own that the server was put back to', async () => {
    const note = await sharedNote();
    const before = vault.server.held(vault.account, 'note', note.id)!;
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    vault.server.plant(vault.account, before);
    await synced(vault);
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
    expect(await noteOf(note.id)).toBeUndefined();
  });

  it('is settled here alone if its id could never be another device\'s', async () => {
    await getDB().put(STORES.DELETIONS, { id: 'old-id', kind: 'note', deletedAt: NOW, synced: false });
    expect(await synced(vault)).toMatchObject({ heldBack: [] });
    expect(pushes(vault)).toEqual([]);
    expect(await deletionOf('old-id')).toMatchObject({ synced: true });
  });
});

it('a note deleted for good in the middle of a conflict is back with the other side, which nobody had decided about, and can be deleted again', async () => {
  const note = await sharedNote('base');
  await changedElsewhere(note.id);
  await noteService.updateNote(note.id, { content: 'mine' });
  expect((await synced(vault)).conflictNoteIds).toEqual([note.id]);

  await noteService.permanentlyDeleteNote(note.id);
  await synced(vault);
  await synced(vault);
  expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(false);
  expect(await noteService.getNote(note.id)).toMatchObject({ content: 'theirs', deleted: false });
  expect(isInConflict(await stateOf(note.id))).toBe(false);
  expect(await getConflictInfo(note.id)).toBeNull();

  await noteService.permanentlyDeleteNote(note.id);
  await synced(vault);
  await synced(vault);
  expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
  expect(await noteOf(note.id)).toBeUndefined();
});

describe('a push that is refused for what the server has', () => {
  it('becomes a conflict, with both sides whole and what they were built on', async () => {
    const note = await sharedNote('base', ['Work']);
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ noteId: note.id, content: 'base', tags: ['Work'], contentHash: note.contentHash })));
    await changedElsewhere(note.id, { tags: ['Home'], color: 'red', extra: { later: 1 } });
    await noteService.updateNote(note.id, { content: 'mine' });
    const outcome = await synced(vault);
    expect(outcome.conflictNoteIds).toContain(note.id);
    expect(await textOf(note.id)).toBe('mine');
    const { conflictData } = (await stateOf(note.id))!;
    expect(conflictData).toMatchObject({
      serverContentHash: token('theirs'), serverHashChain: [token('theirs'), note.contentHash], serverColor: 'red',
      ancestorHash: note.contentHash,
    });
    expect(await getConflictInfo(note.id)).toMatchObject({ serverContent: 'theirs', serverTags: ['Home'] });
    expect(conflictData).not.toHaveProperty('serverAcceptedHash');

    // And it isn't pushed again until the person has chosen
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault).flat().filter(name => name.startsWith('note'))).toEqual([]);
  });

  it('leaves the versions of a note in a conflict to go up', async () => {
    const note = await sharedNote();
    await changedElsewhere(note.id);
    await noteService.updateNote(note.id, { content: 'mine' });
    await synced(vault);
    await addVersion({ versionKey: ID(30), noteId: note.id });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([[`version ${ID(30)}`]]);
  });

  it('counts what was typed since', async () => {
    const { registerPendingSave } = await import('../utils/pendingSave');
    const { isLocked } = await import('../stores/appStore');
    isLocked.set(false);
    const note = await sharedNote();
    await changedElsewhere(note.id);
    await noteService.updateNote(note.id, { content: 'mine' });
    let typed: string | undefined;
    const release = registerPendingSave(async () => {
      if (typed) await noteService.updateNote(note.id, { content: typed });
      typed = undefined;
    });
    afterPush(() => { typed = 'mine, and more'; });
    await synced(vault);
    release();
    expect(await textOf(note.id)).toBe('mine, and more');
    expect(isInConflict(await stateOf(note.id))).toBe(true);
  });

  it('counts what was typed since even if the server went on from what was pushed', async () => {
    const { registerPendingSave } = await import('../utils/pendingSave');
    const { isLocked } = await import('../stores/appStore');
    isLocked.set(false);
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'mine' });
    // An earlier push arrived, though its answer was lost
    vault.server.after = async request => { if (isPush(request)) throw new TypeError('Failed to fetch'); return undefined; };
    await syncSealed(vault.account);
    await changedElsewhere(note.id);
    let typed: string | undefined;
    const release = registerPendingSave(async () => {
      if (typed) await noteService.updateNote(note.id, { content: typed });
      typed = undefined;
    });
    afterPush(() => { typed = 'mine, and more'; });
    await synced(vault);
    release();
    expect(await textOf(note.id)).toBe('mine, and more');
    expect(await getConflictInfo(note.id)).toMatchObject({ serverContent: 'theirs' });
  });

  it('shows what both were built on as the server has it, if the history here hasn\'t', async () => {
    const note = await sharedNote('base');
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ noteId: note.id, content: 'base', contentHash: note.contentHash })));
    await changedElsewhere(note.id);
    await noteService.updateNote(note.id, { content: 'mine' });
    await getDB().clear(STORES.NOTE_VERSIONS);
    let isPulled = false;
    vault.server.before = async ({ path }) => { isPulled ||= path === '/api/v2/sync/pull'; return isPulled ? json({}, 500) : undefined; };
    await syncSealed(vault.account);
    const { conflictData } = (await stateOf(note.id))!;
    expect(await cryptoService.decryptText(JSON.parse(conflictData!.ancestorContent!), requireMasterKey())).toBe('base');
  });

  it('brings a note back that was deleted elsewhere, with its versions', async () => {
    const note = await sharedNote();
    await addVersion({ versionKey: ID(30), noteId: note.id });
    await synced(vault);
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
    vault.server.vaultOf(vault.account).items.delete(`version ${ID(30)}`);
    await noteService.updateNote(note.id, { content: 'still wanted' });
    await synced(vault);
    const head = await serverBody(vault, 'note', note.id);
    expect(head).toMatchObject({ type: 'note', content: 'still wanted' });
    expect(head!.hashChain[1]).toBe(token('gone'));
    expect(vault.server.held(vault.account, 'version', ID(30))).toBeDefined();
  });

  /** An answer that refuses the notes of a push, and has nothing to say for the versions */
  const refusing = (request: FakeRequest, details: object = {}) => {
    const names = itemsOf(request).map(({ kind, id }) => ({ kind, id }));
    const isNote = ({ kind }: { kind: string }) => kind === 'note';
    return json({
      accepted: [], rejected: names.filter(isNote).map(name => ({ ...name, ...details })), skipped: names.filter(name => !isNote(name)), missingBlobs: [],
    });
  };
  const hasNote = (request: FakeRequest) => isPush(request) && itemsOf(request).some(({ kind }) => kind === 'note');
  /** Answer a push with rejections that say nothing more, as long as this says so */
  const withoutHeads = (isSo: (items: WireItem[]) => boolean) => {
    vault.server.before = async request => hasNote(request) && isSo(itemsOf(request)) ? refusing(request) : undefined;
  };

  it('without saying for what is sent by itself, once', async () => {
    const note = await sharedNote();
    await changedElsewhere(note.id);
    await noteService.updateNote(note.id, { content: 'mine' });
    withoutHeads(items => items.length > 1);
    await synced(vault);
    expect(pushes(vault)[1]).toEqual([`note ${note.id}`]);
    expect(isInConflict(await stateOf(note.id))).toBe(true);
  });

  it('takes what was saved meanwhile along when it goes again', async () => {
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'mine' });
    let isFirst = true;
    vault.server.before = async request => {
      if (!hasNote(request) || !isFirst) return undefined;
      isFirst = false;
      await saveTwice(note.id);
      return refusing(request);
    };
    await synced(vault);
    expect((await serverBody(vault, 'note', note.id))!.content).toBe('newer');
    expect(await textsOnServer(vault, note.id)).toContain('older');
  });

  it('without ever saying for what is left unsent and told, and doesn\'t go round and round', async () => {
    const note = await noteService.createNote('mine');
    withoutHeads(() => true);
    const outcome = await synced(vault);
    expect(pushes(vault)).toHaveLength(2);
    expect(outcome.unverified).toEqual([{ kind: 'note', id: note.id, reason: 'noHead' }]);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true });
    // The next sync tries again
    vault.server.before = undefined;
    expect((await synced(vault)).unverified).toEqual([]);
    expect(await serverBody(vault, 'note', note.id)).toBeDefined();
  });

  it.each<[string, (note: Note) => Promise<object>, string]>([
    ['another item\'s seal', async note => ({ ...await sealed(vault.keys, noteBody()), id: note.id }), 'sealed'],
    ['a copy that this push is built on', async note => sealed(vault.keys, noteBody({ id: note.id, hashChain: [note.hashChain![1]] })), 'contradiction'],
    ['a copy that is what was pushed', async note => sealed(vault.keys, noteBody({ id: note.id, hashChain: [note.contentHash!] })), 'contradiction'],
    ['no item at all', async () => ({ what: 1 }), 'unreadable'],
  ])('with %s stores nothing, and tells', async (_what, make, reason) => {
    const shared = await sharedNote();
    await noteService.updateNote(shared.id, { content: 'mine' });
    const note = (await noteOf(shared.id))!;
    const head = await make(note);
    vault.server.before = async request => hasNote(request) ? refusing(request, { head }) : undefined;
    const outcome = await synced(vault);
    expect(outcome.unverified).toMatchObject([{ kind: 'note', id: note.id, reason }]);
    expect(await noteOf(note.id)).toEqual(note);
    expect(isInConflict(await stateOf(note.id))).toBe(false);
    expect(pushes(vault).filter(names => names.includes(`note ${note.id}`))).toHaveLength(1);
  });

  it('by a copy that doesn\'t open goes over that only if the person chose so', async () => {
    const note = await sharedNote();
    const bad = { ...await sealed(vault.keys, noteBody({ id: note.id, hashChain: [token('bad'), note.contentHash!] })), data: vault.server.held(vault.account, 'note', note.id)!.data };
    vault.server.plant(vault.account, bad);
    await noteService.updateNote(note.id, { content: 'mine' });
    for (let n = 0; n < 2; n++) expect((await synced(vault)).unverified).toMatchObject([{ id: note.id, rev: bad.rev }]);
    expect(vault.server.held(vault.account, 'note', note.id)).toMatchObject({ rev: bad.rev });
  });

  it('for no reason that holds is still told of if the pull finds nothing wrong', async () => {
    const note = await sharedNote();
    await noteService.updateNote(note.id, { content: 'mine' });
    withoutHeads(() => true);
    await synced(vault);
    // The next pull brings the note as this device knows it
    vault.server.plant(vault.account, vault.server.held(vault.account, 'note', note.id)!);
    expect((await synced(vault)).unverified).toMatchObject([{ id: note.id, reason: 'noHead' }]);
  });

  it('isn\'t tried again in the rounds that follow in the same sync', async () => {
    const [stuck, other] = [await sharedNote('stuck'), await sharedNote('other')];
    await noteService.updateNote(stuck.id, { content: 'mine' });
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, other.id, [token('gone'), other.contentHash!]));
    vault.server.before = async request => hasNote(request) && itemsOf(request).some(({ id }) => id === stuck.id) ? refusing(request) : undefined;
    // A change made during the pull has to go up in another round
    vault.server.after = async ({ path }) => {
      if (path === '/api/v2/sync/pull') await noteService.updateNote(other.id, { content: 'wanted' });
      return undefined;
    };
    await synced(vault);
    expect(await serverBody(vault, 'note', other.id)).toMatchObject({ content: 'wanted' });
    expect(pushes(vault).filter(names => names.includes(`note ${stuck.id}`))).toHaveLength(2);
  });

  it('shows no ancestor that belongs to another note', async () => {
    const note = await sharedNote();
    const other = await sealed(vault.keys, versionBody({ noteId: ID(2), content: 'of another', contentHash: note.contentHash }));
    await changedElsewhere(note.id);
    await noteService.updateNote(note.id, { content: 'mine' });
    await getDB().clear(STORES.NOTE_VERSIONS);
    vault.server.before = async request => hasNote(request)
      ? refusing(request, { head: vault.server.held(vault.account, 'note', note.id), ancestor: other }) : undefined;
    await synced(vault);
    expect((await stateOf(note.id))?.conflictData?.ancestorContent).toBeUndefined();
  });
});

describe('a search changed on both sides', () => {
  const nameOf = async (id: string) => (await savedSearches.getById(id))?.name;
  it.each<[string, string, string]>([
    ['later there', '2026-12-02T00:00:00.000Z', 'theirs'],
    ['later here', '2026-11-30T00:00:00.000Z', 'mine'],
    ['at the same time', NOW, 'theirs'],
  ])('%s is the later one\'s', async (_what, modifiedAt, winner) => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    const stored = (await getDB().get(STORES.SAVED_SEARCHES, search.id)) as SavedSearch;
    vault.server.plant(vault.account, await sealed(vault.keys, searchBody({ id: search.id, modifiedAt, hashChain: [token('theirs'), stored.contentHash!] })));
    await savedSearches.update(search.id, { name: 'mine' });
    await synced(vault);
    expect(await nameOf(search.id)).toBe(winner);
    const head = await serverBody<'search'>(vault, 'search', search.id);
    expect(head?.name).toBe(winner);
    if (winner === 'mine') expect(head?.hashChain[1]).toBe(token('theirs'));
    expect(await getDB().get(STORES.SAVED_SEARCHES, search.id)).toMatchObject({ needsSync: false, contentHash: head?.contentHash });
  });

  it('keeps the whole chain of the side that it is put on', async () => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    const { contentHash } = (await getDB().get(STORES.SAVED_SEARCHES, search.id)) as SavedSearch;
    vault.server.plant(vault.account, await sealed(vault.keys, searchBody({ id: search.id, hashChain: [token('theirs'), token('between'), contentHash!] })));
    await savedSearches.update(search.id, { name: 'mine' });
    await synced(vault);
    expect((await serverBody<'search'>(vault, 'search', search.id))?.hashChain).toEqual(expect.arrayContaining([token('theirs'), token('between'), contentHash]));
  });

  it('deleted on both sides is over', async () => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    const { contentHash } = (await getDB().get(STORES.SAVED_SEARCHES, search.id)) as SavedSearch;
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, search.id, [token('gone there'), contentHash!], 'search'));
    await savedSearches.permanentDelete(search.id);
    await synced(vault);
    expect(await deletionOf(search.id)).toMatchObject({ synced: true, token: token('gone there') });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('stays if it was deleted elsewhere and changed here', async () => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    const { contentHash } = (await getDB().get(STORES.SAVED_SEARCHES, search.id)) as SavedSearch;
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, search.id, [token('gone'), contentHash!], 'search'));
    await savedSearches.update(search.id, { name: 'mine' });
    await synced(vault);
    expect(await serverBody<'search'>(vault, 'search', search.id)).toMatchObject({ type: 'search', name: 'mine' });
  });

  it('that is changed while it goes up stays unsent', async () => {
    const search = await savedSearches.create('Work', '#work');
    afterPush(() => savedSearches.update(search.id, { name: 'changed since' }));
    await syncSealed(vault.account);
    expect(await getDB().get(STORES.SAVED_SEARCHES, search.id)).toMatchObject({ needsSync: true });
    await synced(vault);
    expect(await serverBody<'search'>(vault, 'search', search.id)).toMatchObject({ name: 'changed since' });
  });
});

describe('a push whose answer never comes', () => {
  const kinds: [string, () => Promise<unknown>][] = [
    ['note', async () => noteService.createNote('mine')],
    ['changed note', async () => { const note = await sharedNote(); await noteService.updateNote(note.id, { content: 'more' }); }],
    ['version', async () => { const note = await sharedNote(); await addVersion({ versionKey: ID(30), noteId: note.id }); }],
    ['search', async () => savedSearches.create('Work', '#work')],
    ['deletion', async () => { const note = await sharedNote(); await noteService.permanentlyDeleteNote(note.id); }],
  ];
  const ends: [string, () => Promise<Response>][] = [
    ['lost', async () => { throw new TypeError('Failed to fetch'); }],
    ['a 502', async () => new Response('', { status: 502 })],
    ['a time-out', async () => new Response('', { status: 408 })],
  ];
  it.each(kinds.flatMap(([kind, make]) => ends.map(([end, answer]) => [kind, end, make, answer] as const)))(
    'for a %s, by %s, is sent again with the same tokens, and taken as known', async (_kind, _end, make, answer) => {
      await make();
      vault.server.requests = [];
      vault.server.after = async request => isPush(request) || request.path === '/api/v2/sync/pull' ? answer() : undefined;
      expect((await syncSealed(vault.account)).stopped).toBeDefined();
      const revs = () => vault.server.requests.filter(isPush).flatMap(itemsOf).map(({ kind, id, rev }) => `${kind} ${id} ${rev}`);
      const first = revs();
      expect(first).not.toEqual([]);

      vault.server.after = undefined;
      vault.server.requests = [];
      const outcome = await synced(vault);
      expect(revs()).toEqual(first);
      expect(outcome).toMatchObject({ conflictNoteIds: [], unverified: [], heldBack: [] });
      vault.server.requests = [];
      await synced(vault);
      expect(pushes(vault)).toEqual([]);
    }
  );

  it.each(kinds)('for a %s is no trouble if the pull that follows brings it', async (_kind, make) => {
    await make();
    vault.server.after = async request => isPush(request) ? json({}, 502) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true, conflictNoteIds: [], lostByServer: [], changedNoteIds: [] });
    vault.server.after = undefined;
    expect(await synced(vault)).toMatchObject({ conflictNoteIds: [], unverified: [], lostByServer: [], changedNoteIds: [] });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });
});

describe('an account that is full', () => {
  it('still takes deletions, first and by themselves, and is still pulled', async () => {
    const gone = await sharedNote('gone');
    await noteService.permanentlyDeleteNote(gone.id);
    await noteService.createNote('new');
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    vault.server.isFull = true;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'overQuota', pushed: 1, changedNoteIds: [ID(1)] });
    expect(vault.server.held(vault.account, 'note', gone.id)?.gone).toBe(true);
    expect(await textOf(ID(1))).toBe('theirs');
    // The first refusal ended it
    expect(pushes(vault)).toHaveLength(2);
    vault.server.isFull = false;
    expect(await synced(vault)).toMatchObject({ pushed: 1 });
  });
});

describe('a push that ends early', () => {
  const answers = (which: (request: FakeRequest) => boolean, answer: () => Response) => {
    vault.server.before = async request => which(request) ? answer() : undefined;
  };
  it.each<[string, () => Response, string]>([
    ['a fault of the server', () => json({}, 500), 'serverError'],
    ['a lost connection', () => { throw new TypeError('Failed to fetch'); }, 'offline'],
    ['a busy server', () => json({}, 429), 'busy'],
    ['a reply that makes no sense', () => new Response('what'), 'unreadableReply'],
    ['a full account', () => json({ code: 'storage_quota_exceeded' }, 507), 'overQuota'],
  ])('by %s doesn\'t stop the pull, and is named', async (_what, answer, stopped) => {
    await noteService.createNote('mine');
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    answers(isPush, answer);
    expect(await syncSealed(vault.account)).toMatchObject({ stopped, hasPulled: true, pushed: 0, changedNoteIds: [ID(1)] });
    expect(await textOf(ID(1))).toBe('theirs');
    expect(pushes(vault)).toHaveLength(1);
    vault.server.before = undefined;
    expect(await synced(vault)).toMatchObject({ pushed: 1 });
  });

  it('is the last of its sync: nothing more goes up, nor in another round', async () => {
    const attachments = [await attachmentService.addAttachment(new File(['one'], 'a.txt', { type: 'text/plain' }))];
    const note = await noteService.createNote('with a file', [], { attachments });
    await synced(vault);
    vault.server.vaultOf(vault.account).blobs.clear();
    vault.server.requests = [];
    await changedElsewhere(note.id, { hashChain: [token('gone'), token('x')] });
    await noteService.updateNote(note.id, { content: 'more' });
    await noteService.createNote('another', [], { attachments });
    await savedSearches.create('Work', '#work');
    answers(request => isPush(request) && itemsOf(request).some(({ kind }) => kind === 'search'), () => json({}, 500));
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true });
    expect(pushes(vault)).toHaveLength(2);
    expect(vault.server.requests.filter(({ method }) => method === 'PUT')).toEqual([]);
  });

  it('is named by what the pull ends with, if that ends too', async () => {
    await noteService.createNote('mine');
    answers(({ path }) => path.startsWith('/api/v2/sync/'), () => new Response('{}', { status: 503, headers: { 'Retry-After': '7' } }));
    const outcome = await syncSealed(vault.account);
    expect(outcome).toMatchObject({ stopped: 'busy', retryAfterSeconds: 7 });
    expect(outcome.hasPulled).toBeUndefined();
  });

  it.each<[string, () => Response, string]>([
    ['the account is disabled', () => json({}, 403), 'disabled'],
    ['sync was switched off there', () => json({ code: 'sealed_sync_off' }, 503), 'switchedOff'],
    ['this app is too old', () => json({ code: 'update_required' }, 426), 'updateRequired'],
  ])('as %s ends the sync', async (_what, answer, stopped) => {
    await noteService.createNote('mine');
    answers(isPush, answer);
    expect((await syncSealed(vault.account)).stopped).toBe(stopped);
    expect(vault.server.requests.some(({ path }) => path === '/api/v2/sync/pull')).toBe(false);
  });
});

describe('an item that the server calls bad', () => {
  it.each<[string, () => void, string]>([
    ['for what it is', () => { vault.server.isBad = ({ kind }) => kind === 'search'; }, 'bad_request'],
    ['for its size', () => {
      vault.server.before = async request => isPush(request) && itemsOf(request).some(({ kind }) => kind === 'search') ? json({}, 413) : undefined;
    }, 'too_large'],
  ])('%s is held back, told of, and stops nothing else', async (_what, arrange, reason) => {
    const search = await savedSearches.create('Work', '#work');
    const note = await noteService.createNote('mine');
    arrange();
    const outcome = await synced(vault);
    expect(outcome.heldBack).toEqual([{ kind: 'search', id: search.id, token: search.contentHash, reason, at: NOW }]);
    expect(await serverBody(vault, 'note', note.id)).toBeDefined();

    // Not tried again as it is, until a day later
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
    later(DAY - 1);
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
    later(1);
    await synced(vault);
    expect(pushes(vault)).toEqual([[`search ${search.id}`]]);

    // Nor once it has changed
    vault.server.requests = [];
    await savedSearches.update(search.id, { name: 'another' });
    vault.server.isBad = () => false;
    vault.server.before = undefined;
    expect((await synced(vault)).heldBack).toEqual([]);
    expect(await serverBody<'search'>(vault, 'search', search.id)).toMatchObject({ name: 'another' });
  });

  it('is found among others, which go up', async () => {
    const all: Note[] = [];
    for (let n = 0; n < 7; n++) all.push(await noteService.createNote(`note ${n}`));
    vault.server.isBad = ({ id }) => id === all[4].id;
    const outcome = await synced(vault);
    expect(outcome.heldBack.map(({ id }) => id)).toEqual([all[4].id]);
    expect(outcome.pushed).toBe(6);
  });

  it('is not to blame if the server calls everything bad, though it answers the pull', async () => {
    for (let n = 0; n < 3; n++) await noteService.createNote(`note ${n}`);
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody()));
    await savedSearches.create('Work', '#work');
    vault.server.isBad = () => true;
    for (const changedNoteIds of [[ID(1)], []]) {
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, heldBack: [], changedNoteIds });
    }
    expect(await textOf(ID(1))).toBe('theirs');
    expect(pushes(vault).flat().filter(name => name.startsWith('search'))).toEqual([]); // It ended before those
    vault.server.isBad = () => false;
    expect(await synced(vault)).toMatchObject({ pushed: 4 });
  });

  it('is not to blame, files that it calls bad as well included', async () => {
    const attachments = [];
    for (const text of ['one', 'two']) attachments.push(await attachmentService.addAttachment(new File([text], 'a.txt', { type: 'text/plain' })));
    await noteService.createNote('with files', [], { attachments });
    vault.server.isBad = () => true;
    vault.server.before = async ({ method }) => method === 'PUT' ? json({}, 400) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, heldBack: [] });

    // Nor if the push then ends for another reason
    vault.server.requests = [];
    vault.server.before = async request => request.method === 'PUT' ? json({}, 400) : isPush(request) ? json({}, 500) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true, heldBack: [] });

    // Nor with nothing but files to send
    vault.server.isBad = () => false;
    vault.server.before = async ({ method }) => method === 'PUT' ? json({}, 503) : undefined;
    await syncSealed(vault.account);
    vault.server.before = async ({ method }) => method === 'PUT' ? json({}, 400) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, pushed: 0, heldBack: [] });
  });

  it('is not to blame with others in a later round, as the pull in between took nothing', async () => {
    const both = [await sharedNote('one'), await sharedNote('two')];
    const search = await savedSearches.create('Work', '#work');
    vault.server.isBad = () => true;
    vault.server.before = async request => {
      if (request.path !== '/api/v2/sync/pull') return undefined;
      vault.server.before = undefined;
      for (const { id, contentHash } of both) {
        vault.server.plant(vault.account, await sealedDeletion(vault.keys, id, [token('gone'), contentHash!]));
        await noteService.updateNote(id, { content: 'typed meanwhile' });
      }
      return undefined;
    };
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', heldBack: [{ id: search.id }] });
  });

  describe('and is a deletion like the others', () => {
    /** Two notes deleted for good, whose deletions the server calls bad */
    async function badDeletions(): Promise<void> {
      for (const { id } of [await sharedNote('one'), await sharedNote('two')]) await noteService.permanentlyDeleteNote(id);
    }

    it('doesn\'t keep the notes from going up, and is held back as they are taken', async () => {
      await badDeletions();
      for (const text of ['good', 'good too']) await noteService.createNote(text);
      vault.server.isBad = ({ gone }) => gone;
      const outcome = await synced(vault);
      expect(outcome).toMatchObject({ pushed: 2, hasPulled: true });
      expect(outcome.heldBack.map(({ kind, reason }) => [kind, reason])).toEqual([['note', 'bad_request'], ['note', 'bad_request']]);
      later(DAY);
      await savedSearches.create('Work', '#work');
      expect(await synced(vault)).toMatchObject({ pushed: 1, heldBack: [{ kind: 'note' }, { kind: 'note' }] });
    });

    it('is not to blame if the notes are called bad as well: the push ends with their first request', async () => {
      await badDeletions();
      await noteService.createNote('good');
      await savedSearches.create('Work', '#work');
      vault.server.isBad = () => true;
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, pushed: 0, heldBack: [] });
      expect(pushes(vault).flat().filter(name => name.startsWith('search'))).toEqual([]);
    });

    it('is not to blame if there is nothing else to send', async () => {
      await badDeletions();
      vault.server.isBad = () => true;
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, heldBack: [] });
    });
  });

  it('and another are held back once the server has taken anything', async () => {
    await noteService.createNote('good');
    await savedSearches.create('one', 'x');
    await savedSearches.create('two', 'y');
    vault.server.isBad = ({ kind }) => kind === 'search';
    expect((await synced(vault)).heldBack).toHaveLength(2);
  });

  it('is forgotten with the item', async () => {
    const note = await noteService.createNote('mine');
    vault.server.isBad = () => true;
    expect((await syncSealed(vault.account)).heldBack).toHaveLength(1);
    await getDB().delete(STORES.NOTES, note.id);
    expect((await synced(vault)).heldBack).toEqual([]);
  });

  it('is held back before it is sent if no client could read it', async () => {
    const search = { id: ID(25), name: 'plain text', query: 'x', order: 1, createdAt: NOW, modifiedAt: NOW, deleted: false, version: 1, needsSync: true, contentHash: token('plain') };
    await getDB().put(STORES.SAVED_SEARCHES, search);
    await noteService.createNote('mine');
    const outcome = await synced(vault);
    expect(outcome).toMatchObject({ pushed: 1, heldBack: [{ kind: 'search', id: ID(25), reason: 'name' }] });
    expect(pushes(vault).flat()).not.toContain(`search ${ID(25)}`);
  });
});
