/** What comes down in a sealed sync, and what it does to what is here */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import type { WireItem } from '../../test/sealedAcceptance';
import {
  closeVault, DAY, encrypt, EARLIER, ID, joinedVault, noteBody, NOW, pushes, searchBody, sealed, sealedDeletion, serverBody, synced, token, versionBody,
  type JoinedVault,
} from '../../test/sealedVault';
import { getSent } from '../../test/sealedRecords';
import { isLocked } from '../stores/appStore';
import type { ConflictData, DeletionRecord, Note, NoteVersion } from '../types';
import { registerPendingSave } from '../utils/pendingSave';
import { getConflictInfo, resolveKeepBoth, resolveKeepMine, resolveKeepServer } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import type { JsonObject, NoteBody } from './sealedBody';
import { syncSealed } from './sealedSync';
import * as savedSearches from './savedSearchRepository';
import { isInConflict, syncRepository } from './syncRepository';
import { openInTab } from '../../test/editorTab';
import { joinAtOnce } from '../../test/joinAtOnce';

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
const versionsOf = (noteId: string): Promise<NoteVersion[]> => getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', noteId);
const isPull = ({ path }: FakeRequest) => path === '/api/v2/sync/pull';
const cursors = () => vault.server.requests.filter(isPull).map(({ body }) => (body as { cursor: string }).cursor);
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const plant = async (item: WireItem | Promise<WireItem>) => vault.server.plant(vault.account, await item);
const plantNote = (over: Parameters<typeof noteBody>[0] = {}) => plant(sealed(vault.keys, noteBody(over)));

/** Do something once, as the first page is on its way */
function duringPull(act: () => unknown): void {
  let isDone = false;
  vault.server.after = async request => {
    if (!isPull(request) || isDone) return undefined;
    isDone = true;
    await act();
    return undefined;
  };
}

/** Notes that both sides have, clean */
async function shared(...texts: string[]): Promise<Note[]> {
  const notes: Note[] = [];
  for (const text of texts) notes.push(await noteService.createNote(text));
  await synced(vault);
  vault.server.requests = [];
  return Promise.all(notes.map(async ({ id }) => (await noteOf(id))!));
}

describe('a pulled note', () => {
  it('is stored whole, with the marks of one that the server has', async () => {
    const body = noteBody({
      tags: ['Work', 'home'], pinned: true, archived: true, archivedAt: EARLIER, locked: true, lockedAt: EARLIER, color: 'red', wordWrap: true,
      syntaxLanguage: 'rust', extra: { later: { deep: [1] } }, hashChain: [token('theirs'), token('before')],
    });
    await plant(sealed(vault.keys, body));
    expect(await synced(vault)).toMatchObject({ pulled: 1, changedNoteIds: [ID(1)] });
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'theirs', tags: ['Work', 'home'], pinned: true, color: 'red', syntaxLanguage: 'rust' });
    expect(await noteOf(ID(1))).toMatchObject({
      needsSync: false, serverHash: token('theirs'), contentHash: token('theirs'), parentHash: token('before'), hashChain: body.hashChain,
      syncedAt: NOW, archivedAt: EARLIER, lockedAt: EARLIER,
    });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('keeps what a later client wrote in it, and sends it back with a change made here', async () => {
    const body = noteBody({ extra: { later: { deep: [1] } }, color: 'red', hashChain: [token('theirs'), token('before')] });
    await plant(sealed(vault.keys, body));
    await synced(vault);
    await noteService.updateNote(ID(1), { content: 'changed here' });
    await synced(vault);
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ extra: body.extra, color: 'red', content: 'changed here', parentHash: token('theirs') });
  });

  it('replaces a clean one, whatever each was built on', async () => {
    const [note] = await shared('mine');
    await plantNote({ id: note.id, hashChain: [token('unrelated')] });
    await synced(vault);
    expect(await textOf(note.id)).toBe('theirs');
  });

  it('changes nothing if it is as it is here', async () => {
    const [note] = await shared('mine');
    const before = JSON.stringify(await noteOf(note.id));
    await plant(vault.server.held(vault.account, 'note', note.id)!);
    expect(await synced(vault)).toMatchObject({ pulled: 0, changedNoteIds: [] });
    expect(JSON.stringify(await noteOf(note.id))).toBe(before);
  });

  it('that is as it is here but for its chain brings that, and the next change goes on from it', async () => {
    const [note] = await shared('mine');
    const body = (await serverBody<'note'>(vault, 'note', note.id))!;
    const hashChain = [note.contentHash!, token('another way')];
    await plantNote({ ...body, hashChain });
    await synced(vault);
    expect(await noteOf(note.id)).toMatchObject({ hashChain, parentHash: token('another way'), needsSync: false });
    expect(await versionsOf(note.id)).toEqual([]);
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
    await noteService.updateNote(note.id, { content: 'mine, and more' });
    expect((await noteOf(note.id))!.hashChain!.slice(1)).toEqual(hashChain);
  });

  it('that is open in the editor, and another by its chain and dates only, is no conflict when everything is pulled again', async () => {
    const [note] = await shared('mine');
    const body = (await serverBody<'note'>(vault, 'note', note.id))!;
    const tab = openInTab((await noteService.getNote(note.id))!);
    const hashChain = [note.contentHash!, token('another way')];
    await plantNote({ ...body, hashChain, modifiedAt: EARLIER, createdAt: EARLIER });
    await getDB().put(STORES.SEALED_SYNC, { ...await syncRepository.openDevice().then(opened => opened!.device), cursor: '', lastFullPull: undefined } as never, 'device');
    expect((await synced(vault)).conflictNoteIds).toEqual([]);
    await tab.save('mine, and more');
    expect((await synced(vault)).conflictNoteIds).toEqual([]);
    expect(isInConflict(await stateOf(note.id) ?? undefined)).toBe(false);
    const sent = (await serverBody<'note'>(vault, 'note', note.id))!;
    expect(sent.content).toBe('mine, and more');
    expect(sent.hashChain.slice(1)).toEqual(hashChain);
  });

  it('with another chain leaves that of an unsent change alone', async () => {
    const [note] = await shared('mine');
    const body = (await serverBody<'note'>(vault, 'note', note.id))!;
    await noteService.updateNote(note.id, { content: 'mine, and more' });
    const before = (await noteOf(note.id))!;
    await plantNote({ ...body, hashChain: [note.contentHash!, token('another way')] });
    await synced(vault);
    expect((await noteOf(note.id))!.hashChain).toEqual(before.hashChain);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'mine, and more', hashChain: before.hashChain });
  });

  it('that this device already went on from changes nothing', async () => {
    const [note] = await shared('mine');
    await noteService.updateNote(note.id, { content: 'mine, and more' });
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 507) : undefined; // Pulled, but not pushed
    await plant(vault.server.held(vault.account, 'note', note.id)!);
    await syncSealed(vault.account);
    expect(await textOf(note.id)).toBe('mine, and more');
    expect(isInConflict(await stateOf(note.id))).toBe(false);
  });

  it('puts an unsent change of this device\'s into a conflict, with the marks of an earlier one gone', async () => {
    const [note] = await shared('base');
    duringPull(() => noteService.updateNote(note.id, { content: 'mine' }));
    await plantNote({ id: note.id, hashChain: [token('theirs'), note.contentHash!] });
    const outcome = await synced(vault);
    expect(outcome.conflictNoteIds).toEqual([note.id]);
    expect(await getConflictInfo(note.id)).toMatchObject({ serverContent: 'theirs' });
    const { conflictData } = (await stateOf(note.id))!;
    expect(conflictData).toMatchObject({ serverCreatedAt: EARLIER, serverDeleted: false, serverLocked: false });
    expect(conflictData!.serverColor).toBeUndefined();
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true, serverHash: note.contentHash });
  });

  it('counts the text that is still being typed as the page comes', async () => {
    const [note] = await shared('base');
    isLocked.set(false);
    let typed: string | undefined;
    const release = registerPendingSave(async () => {
      if (typed) await noteService.updateNote(note.id, { content: typed });
      typed = undefined;
    });
    duringPull(() => { typed = 'typed'; });
    await plantNote({ id: note.id });
    await synced(vault);
    release();
    expect(await textOf(note.id)).toBe('typed');
    expect(isInConflict(await stateOf(note.id))).toBe(true);
  });

  it('counts a change that is made while it is being made ready', async () => {
    const [note] = await shared('base');
    await plantNote({ id: note.id });
    const { encryptText } = (await import('./crypto')).cryptoService;
    const { cryptoService } = await import('./crypto');
    let isDone = false;
    vi.spyOn(cryptoService, 'encryptText').mockImplementation(async (text, key) => {
      if (text === 'theirs' && !isDone) {
        isDone = true;
        await noteService.updateNote(note.id, { content: 'typed' });
      }
      return encryptText.call(cryptoService, text, key);
    });
    await synced(vault);
    expect(isDone).toBe(true);
    expect(await textOf(note.id)).toBe('typed');
    expect(isInConflict(await stateOf(note.id))).toBe(true);
  });

  it('comes back over a deletion that everybody had', async () => {
    const [note] = await shared('mine');
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    const gone = (await deletionOf(note.id))!;
    await plantNote({ id: note.id, hashChain: [token('back'), gone.token!, ...gone.chain!.slice(1)] });
    await synced(vault);
    expect(await textOf(note.id)).toBe('theirs');
    expect(await deletionOf(note.id)).toBeUndefined();
  });

  it('that was lost by a server put back is sent again, with its versions', async () => {
    const [note] = await shared('one');
    const old = vault.server.held(vault.account, 'note', note.id)!;
    await noteService.updateNote(note.id, { content: 'two' });
    await synced(vault);
    const [version] = await versionsOf(note.id);
    vault.server.vaultOf(vault.account).items.delete(`version ${version.versionKey}`);
    await plant(old);
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'two' });
    expect(vault.server.held(vault.account, 'version', version.versionKey)).toBeDefined();
  });

  it('that was lost while there was more to send is followed by all of it, versions included', async () => {
    const [note] = await shared('one');
    const old = vault.server.held(vault.account, 'note', note.id)!;
    await noteService.updateNote(note.id, { content: 'two' });
    await synced(vault);
    const [version] = await versionsOf(note.id);
    vault.server.vaultOf(vault.account).items.delete(`version ${version.versionKey}`);
    await plant(old);
    duringPull(() => noteService.updateNote(note.id, { content: 'three' }));
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'three' });
    expect(vault.server.held(vault.account, 'version', version.versionKey)).toBeDefined();
  });

  it('of a kind that is not known is passed over, and is no fault', async () => {
    await plant({ ...await sealed(vault.keys, noteBody()), kind: 'board' });
    await plantNote({ id: ID(2) });
    expect(await synced(vault)).toMatchObject({ pulled: 1, unverified: [], nameless: 0 });
  });
});

describe('what the server took and then lost', () => {
  const textsOf = async (id: string) => Promise.all((await versionsOf(id)).map(async ({ content }) => cryptoService.decryptText(JSON.parse(content), requireMasterKey())));
  /** Accepted, and then the server was put back to before it, with its versions */
  async function lost(content: string): Promise<{ note: Note; old: string[]; body: NoteBody }> {
    const [note] = await shared('first');
    await noteService.updateNote(note.id, { content });
    await synced(vault);
    const body = (await serverBody<'note'>(vault, 'note', note.id))!;
    const { items } = vault.server.vaultOf(vault.account);
    for (const [name, { item }] of items) if (item.kind === 'version') items.delete(name);
    items.delete(`note ${note.id}`);
    vault.server.requests = [];
    return { note: (await noteOf(note.id))!, old: [note.contentHash!], body };
  }

  it('is kept in the history when another device\'s side takes its place, and goes up', async () => {
    const { note, old } = await lost('an hour of work');
    await plant(sealed(vault.keys, noteBody({ id: note.id, hashChain: [token('theirs'), ...old] })));
    const outcome = await synced(vault);
    expect(await textOf(note.id)).toBe('theirs');
    expect(await textsOf(note.id)).toContain('an hour of work');
    expect(outcome.lostByServer).toEqual([note.id]);
    const there = await Promise.all((await versionsOf(note.id)).map(({ versionKey }) => serverBody<'version'>(vault, 'version', versionKey)));
    // With the history that it had before, which may be lost as well
    expect(there.map(body => body?.content).sort()).toEqual(['an hour of work', 'first']);
  });

  it('needs no copy if the other side holds the same', async () => {
    const { note, old, body } = await lost('the same');
    const count = (await versionsOf(note.id)).length;
    await plant(sealed(vault.keys, noteBody({ ...body, pinned: true, hashChain: [token('theirs'), ...old] })));
    expect((await synced(vault)).lostByServer).toEqual([]);
    expect(await noteOf(note.id)).toMatchObject({ pinned: true, contentHash: token('theirs') });
    expect(await versionsOf(note.id)).toHaveLength(count);
  });

  it.each([false, true])('is held in the bin when a deletion comes that doesn\'t know it (already binned here: %s)', async isBinned => {
    const { note, old } = await lost('an hour of work');
    if (isBinned) await noteService.deleteNote(note.id);
    await plant(sealedDeletion(vault.keys, note.id, [token('gone'), ...old]));
    const outcome = await synced(vault);
    expect(await noteOf(note.id)).toMatchObject({ deleted: true, deletionHeld: true });
    expect(await textOf(note.id)).toBe('an hour of work');
    expect(await versionsOf(note.id)).not.toEqual([]);
    expect(outcome).toMatchObject({ lostByServer: [note.id], heldDeletions: 0 });
  });
});

describe('a note held in the bin, with a text that only this device has, that is brought back elsewhere', () => {
  const openText = (content: string) => cryptoService.decryptText(JSON.parse(content), requireMasterKey());

  /** The text here was never on the server, and the token is that of the deletion */
  async function held(): Promise<Note> {
    const [{ id, hashChain }] = await shared('first');
    await plant(sealedDeletion(vault.keys, id, [token('gone'), ...hashChain!]));
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 500) : undefined;
    await noteService.updateNote(id, { content: 'only here' });
    await syncSealed(vault.account); // Put on top of the deletion, and not sent
    vault.server.before = undefined;
    const mine = (await noteOf(id))!;
    await getDB().put(STORES.NOTES, {
      ...mine, deleted: true, deletedAt: NOW, deletionHeld: true, needsSync: false, contentHash: token('gone'), serverHash: token('gone'), parentHash: hashChain![0],
      hashChain: [token('gone'), ...hashChain!],
    });
    for (const { versionKey } of await versionsOf(id)) await getDB().delete(STORES.NOTE_VERSIONS, versionKey);
    vault.server.requests = [];
    return (await noteOf(id))!;
  }

  it('keeps it in the history, under a token of its own, and it goes up', async () => {
    const { id, hashChain } = await held();
    await plantNote({ id, content: 'back', hashChain: [token('back'), ...hashChain!] });
    expect(await synced(vault)).toMatchObject({ lostByServer: [], conflictNoteIds: [] });
    expect(await noteOf(id)).toMatchObject({ deleted: false, contentHash: token('back'), needsSync: false });
    const [version, ...others] = await versionsOf(id);
    expect(others).toEqual([]);
    expect(await openText(version.content)).toBe('only here');
    expect(hashChain).not.toContain(version.contentHash);
    expect(version.contentHash).toMatch(/^[\w-]{22}$/);
    expect(await serverBody<'version'>(vault, 'version', version.versionKey)).toMatchObject({ content: 'only here', contentHash: version.contentHash });
  });

  it('keeps it on this device if the chain was cut', async () => {
    const { id, hashChain } = await held();
    await plantNote({ id, content: 'back', hashChain: Array.from({ length: 50 }, (_, n) => token(`later ${n}`)) });
    expect(await synced(vault)).toMatchObject({ lostByServer: [] });
    const [version, ...others] = await versionsOf(id);
    expect(others).toEqual([]);
    expect(version.versionKey).toMatch(new RegExp(`^${id}:local:.`));
    expect(hashChain).not.toContain(version.contentHash);
    expect(pushes(vault)).toEqual([]);
  });

  it('needs no copy if it comes back with the same, or if the history has it, however that is encrypted', async () => {
    const { id, hashChain } = await held();
    await plant(sealed(vault.keys, noteBody({ id, content: 'only here', tags: [], wordWrap: true, syntaxLanguage: 'markdown', hashChain: [token('back'), ...hashChain!] })));
    await synced(vault);
    expect(await noteOf(id)).toMatchObject({ contentHash: token('back'), deleted: false });
    expect(await versionsOf(id)).toEqual([]);

    const other = await held();
    await getDB().put(STORES.NOTE_VERSIONS, {
      versionKey: ID(30), noteId: other.id, version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt('only here'), tags: [], attachments: [], wordWrap: true, syntaxLanguage: 'markdown', reason: 'sync',
      contentHash: token('was'),
    } as NoteVersion);
    await plantNote({ id: other.id, content: 'back', hashChain: [token('back too'), ...other.hashChain!] });
    await synced(vault);
    expect((await versionsOf(other.id)).map(({ versionKey }) => versionKey)).toEqual([ID(30)]);
  });
});

it('a note that was binned elsewhere before there were tokens is binned here, though its token is the same', async () => {
  const [note] = await shared('one');
  const body = (await serverBody<'note'>(vault, 'note', note.id))!;
  await plant(sealed(vault.keys, noteBody({ ...body, deleted: true, deletedAt: EARLIER })));
  await synced(vault);
  expect(await noteOf(note.id)).toMatchObject({ deleted: true, needsSync: false, contentHash: note.contentHash });
});

it('another text under the same token takes the place of the one here, which stays in the history', async () => {
  const [note] = await shared('one');
  const body = (await serverBody<'note'>(vault, 'note', note.id))!;
  await plant(sealed(vault.keys, noteBody({ ...body, content: 'other' })));
  expect((await synced(vault)).lostByServer).toEqual([]);
  expect(await textOf(note.id)).toBe('other');
  // Under a token of its own: a version that has the note's may be another state
  const [version, ...others] = await versionsOf(note.id);
  expect(others).toEqual([]);
  expect(version.contentHash).toMatch(/^[\w-]{22}$/);
  expect(version.contentHash).not.toBe(note.contentHash);
  expect(await serverBody<'version'>(vault, 'version', version.versionKey)).toMatchObject({ content: 'one', contentHash: version.contentHash });
});

it.each([
  ['colour', { color: 'no colour' }], ['language', { syntaxLanguage: 'x'.repeat(300) }], ['wrap', { wordWrap: null }],
])('a %s that no client reads back makes no copy of a note that comes back as it went up', async (_what, over) => {
  const { id } = await noteService.createNote('text');
  await getDB().put(STORES.NOTES, { ...(await noteOf(id))!, ...over } as Note);
  for (let n = 0; n < 3; n++) expect(await synced(vault)).toMatchObject({ lostByServer: [], heldBack: [] });
  expect(await versionsOf(id)).toEqual([]);
});

it.each([[false, 'theirs'], [true, 'mine']])('a search with another name under the same token takes the place of the one here, unless that is unsent (%s)', async (isUnsent, expected) => {
  const { id } = await savedSearches.create('mine', '#work');
  await synced(vault);
  const body = (await serverBody<'search'>(vault, 'search', id))!;
  if (isUnsent) await getDB().put(STORES.SAVED_SEARCHES, { ...(await getDB().get(STORES.SAVED_SEARCHES, id))!, needsSync: true });
  await plant(sealed(vault.keys, searchBody({ ...body, name: 'theirs' })));
  if (isUnsent) vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 500) : undefined;
  const outcome = await syncSealed(vault.account);
  const stored = (await getDB().get(STORES.SAVED_SEARCHES, id))!;
  expect(await cryptoService.decryptText(JSON.parse(stored.name), requireMasterKey())).toBe(expected);
  expect(outcome.pulled).toBe(isUnsent ? 0 : 1);
  // The same once more is nothing new
  await plant(sealed(vault.keys, searchBody({ ...body, name: 'theirs' })));
  if (!isUnsent) expect((await synced(vault)).pulled).toBe(0);
});

it('sees no difference in fields it doesn\'t know that another client wrote in another order', async () => {
  const write = (extra: JsonObject, pinned: boolean) => plantNote({ id: ID(1), pinned, extra, hashChain: [token('same')] });
  await write({ later: [{ zeta: 1, alpha: { b: 2, a: 3 } }] }, false);
  await synced(vault);
  await write({ later: [{ alpha: { a: 3, b: 2 }, zeta: 1 }] }, true);
  await synced(vault);

  expect(await noteOf(ID(1))).toMatchObject({ pinned: true });
  expect(await versionsOf(ID(1))).toEqual([]);
});

describe('a conflict that waits', () => {
  async function inConflict(): Promise<Note> {
    const [note] = await shared('base');
    await plantNote({ id: note.id, content: 'first', color: 'red', tags: ['One'], hashChain: [token('first'), note.contentHash!] });
    await noteService.updateNote(note.id, { content: 'mine' });
    await synced(vault);
    expect(isInConflict(await stateOf(note.id))).toBe(true);
    vault.server.requests = [];
    return (await noteOf(note.id))!;
  }
  const dataOf = async (id: string): Promise<ConflictData | undefined> => (await stateOf(id))?.conflictData;

  it('takes a newer side of the server\'s whole', async () => {
    const note = await inConflict();
    await plantNote({ id: note.id, content: 'second', tags: [], hashChain: [token('second'), token('first')], extra: { later: 1 } });
    await synced(vault);
    expect(await getConflictInfo(note.id)).toMatchObject({ serverContent: 'second', serverTags: [] });
    expect((await dataOf(note.id))!.serverColor).toBeUndefined();
    expect(await dataOf(note.id)).toMatchObject({ serverContentHash: token('second'), serverExtra: expect.any(String) });
    expect(await textOf(note.id)).toBe('mine');
    expect(pushes(vault).flat().filter(name => name.startsWith('note'))).toEqual([]);
  });

  it('keeps a side that the newer one doesn\'t know in the history', async () => {
    const note = await inConflict();
    await plantNote({ id: note.id, content: 'second', hashChain: [token('second')] });
    await synced(vault);
    expect((await versionsOf(note.id)).map(({ contentHash }) => contentHash)).toContain(token('first'));
    // Which goes up in the same sync
    expect(pushes(vault).flat().filter(name => name.startsWith('version'))).not.toEqual([]);
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('is with the deletion, if the server\'s side is deleted since', async () => {
    const note = await inConflict();
    await plant(sealedDeletion(vault.keys, note.id, [token('gone'), token('first')]));
    await synced(vault);
    expect(await dataOf(note.id)).toMatchObject({ serverDeletedAt: NOW, serverContentHash: token('gone'), serverHashChain: [token('gone'), token('first')] });
    expect(await getConflictInfo(note.id)).toMatchObject({ isServerDeletion: true, serverContent: 'first' });
    expect(await textOf(note.id)).toBe('mine');
    expect(pushes(vault).flat().filter(name => name.includes('note'))).toEqual([]);
  });

  it('is with the deletion, even if that has the token of the side it deleted', async () => {
    const note = await inConflict();
    await plant(sealedDeletion(vault.keys, note.id, [token('first')]));
    await synced(vault);
    expect(await getConflictInfo(note.id)).toMatchObject({ isServerDeletion: true, serverContent: 'first' });
  });

  it('is over if the server took this side after all', async () => {
    const note = await inConflict();
    const body = { ...await serverBody(vault, 'note', note.id), content: 'mine', hashChain: [note.contentHash!, token('their way'), token('first')] };
    await plantNote(body);
    await synced(vault);
    expect(isInConflict(await stateOf(note.id))).toBe(false);
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false, serverHash: note.contentHash, hashChain: body.hashChain });
  });

  it('is over if the server\'s side went on from this one', async () => {
    const note = await inConflict();
    await plantNote({ id: note.id, content: 'both', hashChain: [token('both'), note.contentHash!, token('first')] });
    await synced(vault);
    expect(isInConflict(await stateOf(note.id))).toBe(false);
    expect(await textOf(note.id)).toBe('both');
  });

  it.each<[string, (id: string) => Promise<unknown>, string]>([
    ['mine', id => resolveKeepMine(id), 'mine'],
    ['theirs', id => resolveKeepServer(id), 'first'],
    ['both', id => resolveKeepBoth(id), 'mine'],
  ])('ends as the person chooses: %s, which every device then has', async (_what, choose, text) => {
    const note = await inConflict();
    await choose(note.id);
    await synced(vault);
    expect(isInConflict(await stateOf(note.id))).toBe(false);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: text });
    expect(await noteOf(note.id)).toMatchObject({ needsSync: false });
    vault.server.requests = [];
    expect(await synced(vault)).toMatchObject({ pushed: 0, conflictNoteIds: [] });
  });

  it('of another joining is replaced by the first pull that brings the note', async () => {
    const note = await inConflict();
    const old = await dataOf(note.id);
    vault.server.vaultOf(vault.account).generation = 2;
    await joinAtOnce((await syncRepository.getSyncKey())!, 2, vault.account.keyId);
    await synced(vault);
    expect(await dataOf(note.id)).toMatchObject({ serverContentHash: token('first'), serverCreatedAt: EARLIER });
    expect(await dataOf(note.id)).not.toHaveProperty('serverAcceptedHash');
    expect(old).toBeDefined();
  });

  it('with a deletion, of another joining, is made whole too, so that keeping the deletion is no change', async () => {
    const note = await inConflict();
    await plant(sealedDeletion(vault.keys, note.id, [token('gone'), token('first')]));
    await synced(vault);
    vault.server.vaultOf(vault.account).generation = 2;
    await joinAtOnce((await syncRepository.getSyncKey())!, 2, vault.account.keyId);
    vault.account.generation = 2;
    await synced(vault);
    expect(await dataOf(note.id)).toMatchObject({ serverContentHash: token('gone'), serverDeletedAt: NOW });
    expect(await dataOf(note.id)).not.toHaveProperty('serverAcceptedHash');
    await resolveKeepServer(note.id);
    await synced(vault);
    expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
  });
});

describe('a deletion that comes', () => {
  const deletedThere = async ({ id, contentHash }: Note) => plant(sealedDeletion(vault.keys, id, [token(`gone ${id.slice(0, 8)}`), contentHash!]));

  it('takes a clean note, its history and its files', async () => {
    const [note] = await shared('mine');
    await noteService.updateNote(note.id, { content: 'more' });
    await synced(vault);
    await deletedThere((await noteOf(note.id))!);
    expect(await synced(vault)).toMatchObject({ changedNoteIds: [note.id], heldDeletions: 0 });
    expect(await noteOf(note.id)).toBeUndefined();
    expect(await versionsOf(note.id)).toEqual([]);
    expect(await stateOf(note.id)).toBeFalsy();
    expect(await deletionOf(note.id)).toMatchObject({ synced: true, deletedAt: NOW });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('takes a note that was only binned here since', async () => {
    const [note] = await shared('mine');
    duringPull(() => noteService.deleteNote(note.id));
    await deletedThere(note);
    await synced(vault);
    expect(await noteOf(note.id)).toBeUndefined();
  });

  it('gives way to an unsent change, which goes on top of it, out of the bin only if it was', async () => {
    const [note, binned] = await shared('one', 'two');
    duringPull(async () => {
      await noteService.updateNote(note.id, { content: 'wanted' });
      await noteService.updateNote(binned.id, { content: 'wanted' });
      await noteService.deleteNote(binned.id);
    });
    await deletedThere(note);
    await deletedThere(binned);
    await synced(vault);
    expect(await serverBody(vault, 'note', note.id)).toMatchObject({ content: 'wanted', deleted: false });
    expect(await serverBody(vault, 'note', binned.id)).toMatchObject({ content: 'wanted', deleted: true });
  });

  it('that takes more than ten notes at once puts them in the bin instead, by the page', async () => {
    const notes = await shared(...Array.from({ length: 12 }, (_, n) => `note ${n}`));
    // The versions of a deleted note are gone there, and don't go up without it
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(40), noteId: notes[3].id, version: 1, createdAt: NOW, syncedAt: NOW, content: await encrypt('old'), tags: [], attachments: [], reason: 'sync', contentHash: token('old') } as NoteVersion);
    await synced(vault);
    vault.server.requests = [];
    for (const note of notes) await deletedThere(note);
    const outcome = await synced(vault);
    expect(outcome.heldDeletions).toBe(12);
    expect(await getDB().count(STORES.NOTES)).toBe(12);
    expect(await noteOf(notes[0].id)).toMatchObject({ deleted: true, deletedAt: NOW, deletionHeld: true, needsSync: false });
    expect(await textOf(notes[0].id)).toBe('note 0');

    // Neither a second pull nor one from the beginning deletes them
    vi.setSystemTime(new Date(Date.now() + 31 * DAY));
    expect(await synced(vault)).toMatchObject({ heldDeletions: 0 });
    expect(await getDB().count(STORES.NOTES)).toBe(12);
    expect(await noteOf(notes[0].id)).toMatchObject({ deletedAt: NOW });
    expect(pushes(vault)).toEqual([]);

    // Nor another deletion, of a device that emptied its own bin
    await plant(sealedDeletion(vault.keys, notes[2].id, [token('again'), ...(await noteOf(notes[2].id))!.hashChain!]));
    expect(await synced(vault)).toMatchObject({ heldDeletions: 0 });
    expect(await noteOf(notes[2].id)).toMatchObject({ deleted: true, deletionHeld: true, deletedAt: NOW, contentHash: token('again') });

    // Restored, a note goes up on top of the deletion, with its versions
    await noteService.restoreNote(notes[0].id);
    expect(await noteOf(notes[0].id)).toMatchObject({ deletionHeld: true });
    await synced(vault);
    expect(await serverBody(vault, 'note', notes[0].id)).toMatchObject({ content: 'note 0', deleted: false });
    expect((await noteOf(notes[0].id))!.deletionHeld).toBeUndefined();
    // Emptied out of the bin, one is gone here, and nothing needs to be told
    await noteService.permanentlyDeleteNote(notes[1].id);
    await synced(vault);
    expect(vault.server.held(vault.account, 'note', notes[1].id)?.gone).toBe(true);
  });

  it('is counted over all the pages of a sync', async () => {
    const notes = await shared(...Array.from({ length: 12 }, (_, n) => `note ${n}`));
    for (const note of notes.slice(0, 6)) await deletedThere(note);
    for (let n = 0; n < 94; n++) await plant(sealed(vault.keys, searchBody({ id: ID(100 + n) })));
    for (const note of notes.slice(6)) await deletedThere(note);
    expect(await synced(vault)).toMatchObject({ heldDeletions: 6 });
    expect(await getDB().count(STORES.NOTES)).toBe(6);
  });

  it.each([[60, 0, 15, 0], [61, 0, 16, 16], [60, 60, 16, 16]])('may be a quarter of the notes that aren\'t in the bin (%i, %i in the bin, %i deleted: %i held)', async (live, binned, deleted, held) => {
    const [note] = await shared('one of many');
    const chain = note.hashChain!;
    for (let n = 1; n < live + binned; n++) await getDB().put(STORES.NOTES, { ...note, id: ID(100 + n), deleted: n >= live });
    for (let n = 1; n <= deleted; n++) await plant(sealedDeletion(vault.keys, ID(100 + n), [token(`gone ${n}`), ...chain]));
    expect(await synced(vault)).toMatchObject({ heldDeletions: held });
  });

  it('of what is in the bin here doesn\'t count', async () => {
    const notes = await shared(...Array.from({ length: 12 }, (_, n) => `note ${n}`));
    for (const { id } of notes) await noteService.deleteNote(id);
    await synced(vault);
    for (const { id } of notes) await deletedThere((await noteOf(id))!);
    expect(await synced(vault)).toMatchObject({ heldDeletions: 0 });
    expect(await getDB().count(STORES.NOTES)).toBe(0);
  });
});

describe('a pulled version', () => {
  it('is stored, even before its note', async () => {
    await plant(sealed(vault.keys, versionBody({ noteId: ID(5) })));
    await synced(vault);
    expect(await versionsOf(ID(5))).toMatchObject([{ versionKey: ID(30), contentHash: token('was'), createdAt: EARLIER }]);
    expect(await getSent('version')).toEqual(new Set([ID(30)]));
    await plantNote({ id: ID(5) });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('that is here already is only marked, and gets the account\'s number', async () => {
    const [note] = await shared('mine');
    await plant(sealed(vault.keys, versionBody({ noteId: note.id })));
    const own = { versionKey: ID(30), noteId: note.id, version: 4, createdAt: NOW, syncedAt: NOW, content: await encrypt('own'), tags: [], attachments: [], reason: 'sync', contentHash: token('was') };
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 507) : undefined;
    await getDB().put(STORES.NOTE_VERSIONS, own as NoteVersion);
    await syncSealed(vault.account);
    expect(await versionsOf(note.id)).toEqual([{ ...own, version: 1 }]);
    expect(await getSent('version')).toContain(ID(30));
  });

  it('under the id of another that is here leaves both, and that one goes up under a new id', async () => {
    const [note] = await shared('mine');
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? json({}, 507) : undefined;
    await getDB().put(STORES.NOTE_VERSIONS, { versionKey: ID(30), noteId: note.id, version: 4, createdAt: NOW, syncedAt: NOW, content: await encrypt('own'), tags: [], attachments: [], reason: 'sync', contentHash: token('own') } as NoteVersion);
    await plant(sealed(vault.keys, versionBody({ noteId: note.id })));
    await syncSealed(vault.account);
    const own = (await versionsOf(note.id)).find(({ contentHash }) => contentHash === token('own'))!;
    expect(own.versionKey).not.toBe(ID(30));
    expect(await versionsOf(note.id)).toHaveLength(2);
    expect(await getSent('version')).toEqual(new Set([ID(30)]));
  });

  it('under the id of another has that one follow in the same sync', async () => {
    const [note] = await shared('mine');
    const own = { versionKey: ID(30), noteId: note.id, version: 4, createdAt: NOW, syncedAt: NOW, content: await encrypt('own'), tags: [], attachments: [], reason: 'sync', contentHash: token('own') };
    duringPull(() => getDB().put(STORES.NOTE_VERSIONS, own as NoteVersion));
    await plant(sealed(vault.keys, versionBody({ noteId: note.id })));
    await synced(vault);
    const renamed = (await versionsOf(note.id)).find(({ contentHash }) => contentHash === token('own'))!;
    expect(await serverBody<'version'>(vault, 'version', renamed.versionKey)).toMatchObject({ content: 'own' });
  });

  it('that comes back for a deleted note goes with the deletion', async () => {
    const [note] = await shared('mine');
    await noteService.permanentlyDeleteNote(note.id);
    await synced(vault);
    await plant(sealed(vault.keys, versionBody({ noteId: note.id })));
    await plant(vault.server.held(vault.account, 'note', note.id)!);
    await synced(vault);
    expect(await versionsOf(note.id)).toEqual([]);
  });
});

describe('a pulled search', () => {
  it('is stored, replaced and deleted', async () => {
    await plant(sealed(vault.keys, searchBody()));
    await synced(vault);
    expect(await savedSearches.getAll()).toMatchObject([{ id: ID(20), name: 'theirs', query: '#work' }]);
    await plant(sealed(vault.keys, searchBody({ name: 'renamed', hashChain: [token('next'), token('their search')] })));
    await synced(vault);
    expect(await savedSearches.getAll()).toMatchObject([{ name: 'renamed' }]);
    await plant(sealedDeletion(vault.keys, ID(20), [token('gone'), token('next')], 'search'));
    await synced(vault);
    expect(await savedSearches.getAll()).toEqual([]);
    expect(await deletionOf(ID(20))).toMatchObject({ kind: 'search', synced: true });
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('that is as it is here changes nothing', async () => {
    await plant(sealed(vault.keys, searchBody()));
    await synced(vault);
    const before = await getDB().get(STORES.SAVED_SEARCHES, ID(20));
    vi.setSystemTime(new Date(Date.parse(NOW) + DAY));
    await plant(vault.server.held(vault.account, 'search', ID(20))!);
    expect(await synced(vault)).toMatchObject({ pulled: 0 });
    expect(await getDB().get(STORES.SAVED_SEARCHES, ID(20))).toEqual(before);
  });

  it('comes back over a deletion', async () => {
    await plant(sealed(vault.keys, searchBody()));
    await synced(vault);
    await plant(sealedDeletion(vault.keys, ID(20), [token('gone'), token('their search')], 'search'));
    await synced(vault);
    await plant(sealed(vault.keys, searchBody({ hashChain: [token('back'), token('gone')] })));
    await synced(vault);
    expect(await savedSearches.getAll()).toHaveLength(1);
    expect(await deletionOf(ID(20))).toBeUndefined();
  });
});

describe('an item that can\'t be verified', () => {
  it.each<[string, () => Promise<WireItem>, string]>([
    ['sealed with another key', async () => ({ ...await sealed(vault.keys, noteBody()), id: ID(2) }), 'sealed'],
    ['whose rev is another\'s', async () => ({ ...await sealed(vault.keys, noteBody({ id: ID(2) })), rev: token('x') }), 'sealed'],
  ])('%s is told of, and nothing of it is stored', async (_what, make, reason) => {
    await plant(make());
    await plantNote({ id: ID(3) });
    const outcome = await synced(vault);
    expect(outcome.unverified).toMatchObject([{ kind: 'note', id: ID(2), reason, rev: expect.any(String) }]);
    expect(await getDB().getAllKeys(STORES.NOTES)).toEqual([ID(3)]);
    // The pull went on, and says it again though nothing more comes
    vault.server.requests = [];
    expect((await synced(vault)).unverified).toHaveLength(1);
    expect(cursors()).toEqual([expect.stringMatching(/^v2\.1\.[1-9]/)]);

    await plantNote({ id: ID(2) });
    expect((await synced(vault)).unverified).toEqual([]);
    expect(await textOf(ID(2))).toBe('theirs');
  });

  it('leaves the copy that is here as it is', async () => {
    const [note] = await shared('mine');
    await plant({ ...await sealed(vault.keys, noteBody()), id: note.id });
    await synced(vault);
    expect(await noteOf(note.id)).toEqual(note);
  });

  it('is only counted once 1,000 are recorded, until everything is pulled again', async () => {
    const bad = (await sealed(vault.keys, noteBody()));
    for (let n = 0; n < 1003; n++) await plant({ ...bad, id: ID(1000 + n) });
    for (let n = 0; n < 2; n++) {
      const outcome = await synced(vault);
      expect(outcome.unverified).toHaveLength(1000);
      expect(outcome.unverifiedMore).toBe(3);
    }
    // One that is recorded is still kept up to date
    await plant({ ...await sealed(vault.keys, noteBody({ hashChain: [token('later')] })), id: ID(1000) });
    const outcome = await synced(vault);
    expect(outcome.unverified).toHaveLength(1000);
    expect(outcome.unverified.find(({ id }) => id === ID(1000))?.rev).not.toBe(bad.rev);
    expect(outcome.unverifiedMore).toBe(3);

    for (let n = 0; n < 1001; n++) await plantNote({ id: ID(1000 + n) });
    vi.setSystemTime(new Date(Date.now() + 31 * DAY));
    expect(await synced(vault)).toMatchObject({ unverified: [{ id: ID(2001) }, { id: ID(2002) }], unverifiedMore: 0 });
  });

  it('is only counted too if it is the answers to pushes that say so, anew in each sync', async () => {
    for (let n = 0; n < 1000; n++) await plant({ ...await sealed(vault.keys, noteBody()), id: ID(1000 + n) });
    await synced(vault);
    await noteService.createNote('mine');
    vault.server.before = async ({ path, body }) => path === '/api/v2/sync/push'
      ? json({ accepted: [], rejected: (body as { items: WireItem[] }).items.map(({ kind, id }) => ({ kind, id })), skipped: [], missingBlobs: [] }) : undefined;
    for (let n = 0; n < 2; n++) expect(await synced(vault)).toMatchObject({ unverifiedMore: 1 });
  });

  it('is counted if it has no name', async () => {
    vault.server.after = async (request, response) => {
      if (!isPull(request)) return undefined;
      const page = await response.json() as { items: unknown[] };
      return json({ ...page, items: [...page.items, 7, { kind: 'note' }] });
    };
    expect(await synced(vault)).toMatchObject({ nameless: 2, unverified: [] });
  });
});

describe('the cursor', () => {
  const many = async (count: number) => { for (let n = 0; n < count; n++) await plantNote({ id: ID(100 + n) }); };

  it('is stored with each page, so an interrupted pull goes on from there', async () => {
    await many(250);
    let pulls = 0;
    vault.server.before = async request => isPull(request) && ++pulls === 3 ? json({}, 500) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', pulled: 200 });
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'v2.1.200' });
    expect((await syncRepository.getSealedDevice())!.lastFullPull).toBeUndefined();
    vault.server.requests = [];
    vault.server.before = undefined;
    expect(await synced(vault)).toMatchObject({ pulled: 50 });
    expect(cursors()).toEqual(['v2.1.200']);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'v2.1.250', lastFullPull: NOW });
  });

  it('that a server doesn\'t move on with more to come is a reply that makes no sense', async () => {
    await many(1);
    vault.server.after = async (request, response) => isPull(request)
      ? json({ ...await response.json() as object, items: [], hasMore: true, nextCursor: '' }) : undefined;
    expect((await syncSealed(vault.account)).stopped).toBe('unreadableReply');
    expect(cursors()).toHaveLength(1);
  });

  it('that never comes to an end is a reply that makes no sense, once far more came than there was said to be', async () => {
    let page = 0;
    const items = Array.from({ length: 100 }, () => ({}));
    vault.server.before = async request => isPull(request)
      ? json({ items, nextCursor: `page-${++page}`, hasMore: true, remaining: page === 1 ? 60 : 9_000_000, inboxCount: 0 })
      : undefined;
    expect((await syncSealed(vault.account)).stopped).toBe('unreadableReply');
    // Twice what was said at first and 10,000 more
    expect(cursors()).toHaveLength(102);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'page-101' });
  });

  it('that comes back in the same pull is a reply that makes no sense, and nothing of its page is stored', async () => {
    await many(1);
    const item = vault.server.held(vault.account, 'note', ID(100))!;
    // Each page has something, and moves on from the one before it
    vault.server.before = async request => {
      if (!isPull(request)) return undefined;
      if (cursors().length > 10) throw new Error('round and round');
      const from = cursors().at(-1);
      return json({ items: [item], nextCursor: from === 'one' ? 'two' : 'one', hasMore: true, remaining: 1, inboxCount: 0 });
    };
    expect((await syncSealed(vault.account)).stopped).toBe('unreadableReply');
    expect(cursors()).toEqual(['', 'one', 'two']);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'two' });
    expect((await syncRepository.getSealedDevice())!.lastFullPull).toBeUndefined();

    // Nor does the next pull go round, and one that finds an end is as any other
    vault.server.requests = [];
    expect((await syncSealed(vault.account)).stopped).toBe('unreadableReply');
    expect(cursors()).toEqual(['two', 'one']);
    vault.server.before = undefined;
    await synced(vault);
  });

  it('may stay where it is on the last page', async () => {
    await many(1);
    await synced(vault);
    vault.server.requests = [];
    await synced(vault);
    expect(cursors()).toEqual(['v2.1.1']);
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'v2.1.1' });
  });

  it('starts again every 30 days, and finds what was missed', async () => {
    await many(1);
    await synced(vault);
    await getDB().delete(STORES.NOTES, ID(100)); // Lost, however that came
    vi.setSystemTime(new Date(Date.parse(NOW) + 30 * DAY - 1));
    await synced(vault);
    expect(await noteOf(ID(100))).toBeUndefined();
    vi.setSystemTime(new Date(Date.parse(NOW) + 30 * DAY));
    vault.server.requests = [];
    await synced(vault);
    expect(cursors()).toEqual(['']);
    expect(await noteOf(ID(100))).toBeDefined();
    expect(await syncRepository.getSealedDevice()).toMatchObject({ lastFullPull: new Date().toISOString() });
    vault.server.requests = [];
    await synced(vault);
    expect(cursors()).toEqual(['v2.1.1']);
  });

  it('goes on from its place in such a pull too, and uploads nothing that the server merely lacks', async () => {
    const [note] = await shared('mine');
    await many(150);
    await synced(vault);
    vault.server.vaultOf(vault.account).items.delete(`note ${note.id}`);
    vi.setSystemTime(new Date(Date.parse(NOW) + 40 * DAY));
    let pulls = 0;
    vault.server.before = async request => isPull(request) && ++pulls === 2 ? json({}, 500) : undefined;
    vault.server.requests = [];
    await syncSealed(vault.account);
    expect(cursors()[0]).toBe('');
    vault.server.requests = [];
    vault.server.before = undefined;
    await synced(vault);
    expect(cursors()).toEqual([expect.stringMatching(/^v2\.1\.1\d\d$/)]);
    expect(pushes(vault)).toEqual([]);
    expect(await syncRepository.getSealedDevice()).not.toHaveProperty('isPullingAll', true);
  });

  it('starts from the beginning after a sync of version 1', async () => {
    await syncRepository.updateMetadata({ pullCursor: 'v1 cursor' });
    await synced(vault);
    expect(cursors()).toEqual(['']);
  });

  it('is forgotten with what can\'t be verified, once everything comes again', async () => {
    await plant({ ...await sealed(vault.keys, noteBody()), id: ID(2) });
    await synced(vault);
    vault.server.vaultOf(vault.account).items.clear();
    vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
    expect((await synced(vault)).unverified).toEqual([]);
  });

  it('is still told if it is about what this device sent, though everything comes again', async () => {
    const { id } = await noteService.createNote('mine');
    // It refuses the note, and then doesn't say for what
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push'
      ? json({ accepted: [], rejected: [{ kind: 'note', id }], skipped: [], missingBlobs: [] }) : undefined;
    expect((await synced(vault)).unverified).toEqual([{ kind: 'note', id, reason: 'noHead' }]);
    vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
    expect((await synced(vault)).unverified).toEqual([{ kind: 'note', id, reason: 'noHead' }]);
    expect((await syncRepository.getSealedDevice())!.lastFullPull).toBe(new Date().toISOString());
    vault.server.before = undefined;
    expect((await synced(vault)).unverified).toEqual([]);
  });

  it.each(['the note comes again', 'everything comes again'])('changes nothing about what the server said of a push that it refused, though %s before the next one gets through', async what => {
    const [{ id }] = await shared('shared');
    await noteService.updateNote(id, { content: 'mine' });
    const refusing = (answer: () => Response) => { vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? answer() : undefined; };
    refusing(() => json({ accepted: [], rejected: [{ kind: 'note', id }], skipped: [], missingBlobs: [] }));
    const versions = await versionsOf(id);
    for (const { versionKey } of versions) await getDB().delete(STORES.NOTE_VERSIONS, versionKey);
    const told = [{ kind: 'note', id, reason: 'noHead' }];
    expect((await synced(vault)).unverified).toEqual(told);

    refusing(() => json({}, 500));
    if (what === 'the note comes again') vault.server.plant(vault.account, vault.server.held(vault.account, 'note', id)!);
    else vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
    vault.server.requests = [];
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true, unverified: told });

    vault.server.before = undefined;
    expect((await synced(vault)).unverified).toEqual([]);
    expect(await noteOf(id)).toMatchObject({ needsSync: false });
  });
});

it('a note purged from the bin is a deletion for every device', async () => {
  const [note] = await shared('mine');
  await noteService.deleteNote(note.id);
  await synced(vault);
  await noteService.purgeOldDeletedNotes(); // Its 30 days start
  vi.setSystemTime(new Date(Date.parse(NOW) + 31 * DAY));
  expect(await noteService.purgeOldDeletedNotes()).toBe(1);
  await synced(vault);
  expect(vault.server.held(vault.account, 'note', note.id)?.gone).toBe(true);
});
