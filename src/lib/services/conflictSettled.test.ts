/**
 * Settling a conflict once this device has joined a sealed account: only the one that was on the
 * screen, never as if a deletion were an empty note, and never without what can't be read.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('uuid', () => ({ v4: () => crypto.randomUUID() }));

import { cleanupTestDB } from '../../test/db-utils';
import { BEFORE, fillVault, fixRandomness, MAIN, NOW, openVault, readRows, sealedFields } from '../../test/changedVault';
import { KEY_ID, SYNC_KEY } from '../../test/secrets';
import { ConflictChangedError } from '../errors';
import type { ConflictData, Note } from '../types';
import { backupSchedulerService } from './backupSchedulerService';
import {
  getConflictInfo, resolveKeepBoth, resolveKeepBothDrawings, resolveKeepMine, resolveKeepServer, resolveMerge, storeConflict,
} from './conflictService';
import { cryptoService } from './crypto';
import { closeDB, getDB, STORES } from './db';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { isUnsent, syncRepository } from './syncRepository';
import { versionRepository } from './versionRepository';
import { joinAtOnce } from '../../test/joinAtOnce';

const CHOICES: [string, (id: string, side?: string) => Promise<unknown>][] = [
  ['mine', resolveKeepMine],
  ['the server\'s', resolveKeepServer],
  ['both', resolveKeepBoth],
  ['both drawings', resolveKeepBothDrawings],
  ['a merge', (id, side) => resolveMerge(id, 'merged', ['both'], side)],
];
const stored = async (id = MAIN) => (await noteRepository.getById(id))!;
const conflictOf = async () => (await syncRepository.getNoteSyncMetadata(MAIN))?.conflictData;
const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, keyManager.getMasterKey()!.key));
const change = async (over: Partial<ConflictData>) => storeConflict(MAIN, { ...(await conflictOf())!, ...over });
const newer = async (): Promise<Partial<ConflictData>> => ({
  serverContent: await encrypt('newer'), serverContentHash: 'server 2', serverHashChain: ['server 2', 'server'],
});
const DELETION: Partial<ConflictData> = {
  serverDeletedAt: BEFORE, serverContentHash: 'deletion', serverParentHash: 'server', serverHashChain: ['deletion', 'server', 'main old'],
};

beforeEach(async () => {
  fixRandomness();
  vi.spyOn(backupSchedulerService, 'onNoteUpdated').mockResolvedValue();
  await openVault();
});
afterEach(async () => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
});

async function joinedInConflict() {
  await fillVault('in conflict', { drawing: true, sealed: await sealedFields() });
  await joinAtOnce(SYNC_KEY, 1, KEY_ID);
  vi.setSystemTime(new Date(NOW));
  return stored();
}

describe('a conflict whose other side is no longer the one that was shown', () => {
  it.each(CHOICES)('is not settled by keeping %s', async (_which, resolve) => {
    await joinedInConflict();
    const shown = (await getConflictInfo(MAIN))!.side;
    await change(await newer());
    const before = await readRows();
    await expect(resolve(MAIN, shown)).rejects.toBeInstanceOf(ConflictChangedError);
    expect(await readRows()).toEqual(before);

    const { side, serverContent } = (await getConflictInfo(MAIN))!;
    expect(serverContent).toBe('newer');
    await resolve(MAIN, side);
    expect(await conflictOf()).toBeUndefined();
  });

  it.each(CHOICES)('is not settled by keeping %s, if the new one came at the last moment', async (_which, resolve) => {
    await joinedInConflict();
    const shown = (await getConflictInfo(MAIN))!.side;
    const later = await newer();
    const files = await getDB().count(STORES.ATTACHMENTS);
    // The settling transaction is the first to write to the history
    const open = getDB().transaction.bind(getDB());
    const state = { ...(await syncRepository.getNoteSyncMetadata(MAIN))! };
    state.conflictData = { ...state.conflictData!, ...later };
    let ran = false;
    const spy = vi.spyOn(getDB(), 'transaction').mockImplementation(((stores: string[], mode: never) => {
      if (!ran && mode === 'readwrite' && stores.includes(STORES.NOTE_VERSIONS)) {
        ran = true;
        const tx = open(STORES.SYNC_METADATA as never, 'readwrite');
        void tx.objectStore!(STORES.SYNC_METADATA as never).put(state as never, `note:${MAIN}` as never);
      }
      return open(stores as never, mode);
    }) as never);
    await expect(resolve(MAIN, shown)).rejects.toBeInstanceOf(ConflictChangedError);
    spy.mockRestore();

    expect(ran).toBe(true);
    expect((await conflictOf())?.serverContentHash).toBe('server 2');
    expect((await stored()).needsSync).toBe(false);
    expect(await getDB().count(STORES.ATTACHMENTS)).toBe(files); // nothing of a copy is left
  });

  it('is not settled if a deletion took its place, or it was settled already', async () => {
    await joinedInConflict();
    const shown = (await getConflictInfo(MAIN))!.side;
    await change(DELETION);
    await expect(resolveKeepMine(MAIN, shown)).rejects.toBeInstanceOf(ConflictChangedError);
    await resolveKeepMine(MAIN, (await getConflictInfo(MAIN))!.side);
    await expect(resolveKeepServer(MAIN, shown)).rejects.toBeInstanceOf(ConflictChangedError);
  });

  it('is settled with what was typed here meanwhile', async () => {
    await joinedInConflict();
    const shown = (await getConflictInfo(MAIN))!.side;
    await noteService.updateNote(MAIN, { content: 'typed' });
    await resolveKeepMine(MAIN, shown);
    expect((await noteService.getNote(MAIN))?.content).toBe('typed');
    expect((await stored()).parentHash).toBe('server');
  });
});

describe('a conflict with a deletion', () => {
  const COMES: [string, Partial<ConflictData>][] = [['whole', {}], ['from another account', { serverAcceptedHash: 'main old' }]];
  const TEXTLESS = async (): Promise<Partial<ConflictData>> => ({ serverContent: await encrypt(''), serverTags: [], serverAttachments: [], serverPinned: false });
  const cases = COMES.flatMap(([how, mark]) => (['the last copy', 'no text'] as const).map(holds => ({ how, mark, holds })));

  async function withDeletion({ mark, holds }: (typeof cases)[number]) {
    const was = await joinedInConflict();
    await change({ ...DELETION, ...mark, ...(holds === 'no text' && await TEXTLESS()) });
    return was;
  }
  /** All that the person wrote or chose, which no choice may change */
  const contents = ({ content, tags, attachments, pinned, color, extra, syntaxLanguage, wordWrap, archived, locked }: Note) =>
    ({ content, tags, attachments, pinned, color, extra, syntaxLanguage, wordWrap, archived, locked });

  it.each(cases)('$how, with $holds: offers no drawings of it, and says that it is one', async given => {
    await withDeletion(given);
    expect(await getConflictInfo(MAIN)).toMatchObject({ isServerDeletion: true, offersBothDrawings: false });
  });

  it.each(cases)('$how, with $holds: keeping the server\'s bins the note as it is here', async given => {
    const was = await withDeletion(given);
    await resolveKeepServer(MAIN);
    const note = await stored();
    const state = (await syncRepository.getNoteSyncMetadata(MAIN)) ?? undefined;
    expect(contents(note)).toEqual(contents(was));
    expect(note).toMatchObject({ deleted: true, deletedAt: NOW });
    if (given.how === 'whole') {
      expect(note).toMatchObject({ contentHash: 'deletion', hashChain: DELETION.serverHashChain, deletionHeld: true });
      expect(isUnsent(note, state)).toBe(false);
    } else {
      expect(note.hashChain).toEqual([note.contentHash, ...DELETION.serverHashChain!]);
      expect(isUnsent(note, state)).toBe(true);
      expect(note.onlyBinned).toBeFalsy();
    }
    expect(await versionRepository.getVersionsForNote(MAIN)).toHaveLength(1);
  });

  it.each(cases.flatMap(given => ([['mine', resolveKeepMine], ['both', resolveKeepBoth], ['both drawings', resolveKeepBothDrawings]] as const)
    .map(([which, resolve]) => ({ ...given, which, resolve }))))(
    '$how, with $holds: keeping $which keeps the note on the deletion\'s chain, and makes nothing else', async ({ resolve, ...given }) => {
      const was = await withDeletion(given);
      const counts = async () => Promise.all([STORES.NOTES, STORES.NOTE_VERSIONS, STORES.ATTACHMENTS].map(store => getDB().count(store)));
      const before = await counts();
      const made = await resolve(MAIN);
      const note = await stored();
      expect(contents(note)).toEqual(contents(was));
      expect(note).toMatchObject({ deleted: false, needsSync: true, parentHash: 'deletion' });
      expect(note.hashChain).toEqual([note.contentHash, ...DELETION.serverHashChain!]);
      // What the note was at the server before it was deleted there had a file, which is nobody's now
      const [notes, versions, files] = before;
      expect(await counts()).toEqual([notes, versions, given.holds === 'the last copy' ? files - 1 : files]);
      if (made !== undefined) expect(made).toBe(MAIN);
    });

  it('a merge has the files of this side only', async () => {
    const was = await withDeletion(cases[0]);
    await resolveMerge(MAIN, 'merged', []);
    expect((await stored()).attachments).toEqual(was.attachments);
  });

  it('keeping the server\'s is possible even if the last copy can\'t be read', async () => {
    await joinedInConflict();
    await change({ ...DELETION, serverContent: 'nonsense' });
    await resolveKeepServer(MAIN);
    expect((await stored()).deletionHeld).toBe(true);
  });
});

describe('a side to be kept that can\'t be read whole', () => {
  const BAD = JSON.stringify({ ciphertext: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAA', iv: 'AAAAAAAAAAAAAAAA' });
  const HERE: [string, (note: Note) => Partial<Note>][] = [
    ['tags', () => ({ tags: [BAD] })],
    ['extra', () => ({ extra: BAD })],
    ['a file\'s name', ({ attachments: [file] }) => ({ attachments: [{ ...file, filename: BAD }] })],
    ['a file\'s extra', ({ attachments: [file] }) => ({ attachments: [{ ...file, extra: BAD }] })],
  ];
  const THERE: [string, (conflict: ConflictData) => Partial<ConflictData>][] = [
    ['tags', ({ serverTags }) => ({ serverTags: [...serverTags, BAD] })],
    ['extra', () => ({ serverExtra: BAD })],
    ['a file\'s name', ({ serverAttachments: [file] }) => ({ serverAttachments: [{ ...file, filename: BAD }] })],
    ['a file\'s extra', ({ serverAttachments: [file] }) => ({ serverAttachments: [{ ...file, extra: BAD }] })],
  ];
  const refuses = async (resolve: () => Promise<unknown>) => {
    const before = await readRows();
    await expect(resolve()).rejects.toThrow();
    expect(await readRows()).toEqual(before);
  };

  it.each(HERE.flatMap(([what, spoil]) => CHOICES.filter(([, choice]) => choice !== resolveKeepServer).map(([which, choice]) => ({ what, spoil, which, choice }))))(
    '$what here stops keeping $which', async ({ what, spoil, which, choice }) => {
      const note = await joinedInConflict();
      await getDB().put(STORES.NOTES, { ...note, ...spoil(note) });
      if (which === 'a merge' && what === 'tags') await choice(MAIN); // It brings its own
      else await refuses(() => choice(MAIN));
    });

  it.each(HERE)('%s here doesn\'t stop taking the server\'s', async (_what, spoil) => {
    const note = await joinedInConflict();
    await getDB().put(STORES.NOTES, { ...note, ...spoil(note) });
    await resolveKeepServer(MAIN);
    expect((await stored()).contentHash).toBe('server');
  });

  it.each(THERE.flatMap(([what, spoil]) => ([['the server\'s', resolveKeepServer], ['both', resolveKeepBoth]] as const).map(([which, choice]) => ({ what, spoil, which, choice }))))(
    '$what there stops keeping $which', async ({ spoil, choice }) => {
      await joinedInConflict();
      await change(spoil((await conflictOf())!));
      await refuses(() => choice(MAIN));
    });

  it.each([
    ...THERE, ['no tags', () => ({ serverTags: undefined }) as unknown as Partial<ConflictData>] as typeof THERE[number],
  ].flatMap(([what, spoil]) => [true, false].map(joined => ({ what, spoil, joined }))))('$what there doesn\'t stop keeping mine (joined: $joined)', async ({ spoil, joined }) => {
    await joinedInConflict();
    if (!joined) await syncRepository.leave();
    await change(spoil((await conflictOf())!));
    expect(await getConflictInfo(MAIN)).not.toBeNull();
    await resolveKeepMine(MAIN);
    expect(await conflictOf()).toBeUndefined();
  });

  /** Of a server that lies, or from another key, or as an older client stored it */
  const WHOLE: [string, (conflict: ConflictData) => Partial<ConflictData>][] = [
    ['its text', () => ({ serverContent: BAD })],
    ['text that is no JSON', () => ({ serverContent: 'nonsense' })],
    ['anything of it', ({ serverAttachments: [file] }) => ({
      serverContent: BAD, serverTags: [BAD], serverExtra: BAD, serverAttachments: [{ ...file, filename: BAD, extra: BAD }],
      ancestorHash: 'main old', ancestorContent: BAD, ancestorTags: [BAD],
    })],
    ['what isn\'t even there', () => ({
      serverContent: undefined, serverTags: undefined, serverAttachments: undefined, serverModifiedAt: undefined, serverContentHash: undefined, serverHashChain: undefined,
    }) as unknown as Partial<ConflictData>],
  ];
  it.each(WHOLE.flatMap(([what, spoil]) => [true, false].map(joined => ({ what, spoil, joined }))))(
    'mine can be kept in a conflict that can be opened without $what (joined: $joined)', async ({ spoil, joined }) => {
      await joinedInConflict();
      if (!joined) await syncRepository.leave();
      const note = await stored();
      await change(spoil((await conflictOf())!));

      const info = (await getConflictInfo(MAIN))!;
      expect(info).toMatchObject({ serverContent: null, offersBothDrawings: false, isServerDeletion: false });
      expect(info.serverTags).toEqual(expect.any(Array));
      await resolveKeepMine(MAIN, info.side);

      expect(await conflictOf()).toBeUndefined();
      const kept = await stored();
      expect(kept).toMatchObject({ content: note.content, tags: note.tags, needsSync: true });
      expect(kept.attachments.slice(0, note.attachments.length)).toEqual(note.attachments);
      // Nobody can read it there either
      expect((await versionRepository.getVersionsForNote(MAIN)).filter(({ content }) => content === BAD || content === undefined)).toEqual([]);
    });

  it('a file there whose name can be read comes along with mine, and another doesn\'t', async () => {
    const note = await joinedInConflict();
    const { serverAttachments: [file] } = (await conflictOf())!;
    await change({ serverContent: BAD, serverAttachments: [{ ...file, id: 'c0000000-0000-4000-8000-000000000001', filename: BAD }, file] });
    await resolveKeepMine(MAIN);
    expect((await stored()).attachments.map(({ id }) => id)).toEqual([...note.attachments.map(({ id }) => id), file.id]);
  });
});
