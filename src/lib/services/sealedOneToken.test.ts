/**
 * The other side of an open conflict has a token that is neither this side's nor in its chain
 * (docs/sync-protocol.md, "The same note on both sides"). Version 1 could leave both with one, and
 * then a sync ended the conflict with nobody asked, and one side was gone without a trace.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import rules from '../../../docs/sync-rules-fixture.json';
import { quickPasswords } from '../../test/movingVault';
import { connect, hash, oldNote, oldVault, putRows, reopen, wrappedFor } from '../../test/oldVault';
import { caseBodies, type SameNoteCase } from '../../test/sameNote';
import { closeVault, EARLIER, encrypt, ID, noteBody, NOW, sealed, sealedDeletion, serverBody, synced, textsOnServer, token, type JoinedVault } from '../../test/sealedVault';
import { OTHER_KEY_ID, OTHER_SYNC_KEY, PASSWORD } from '../../test/secrets';
import type { Note, NoteSyncMetadata, SealedDevice } from '../types';
import { apartFrom } from './chain';
import { asServerSide, conflictState, raiseConflictWithStoredNote, resolveKeepBoth, resolveKeepMine, resolveKeepServer } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import { isSameNote } from './pullRules';
import type { NoteBody } from './sealedBody';
import { deriveSyncKeys } from './sealedFormat';
import { join } from './sealedJoin';
import { syncSealed } from './sealedSync';
import { deleteUnreferencedAttachments } from './storageCleanupService';
import { isInConflict, syncRepository } from './syncRepository';

it.each(rules.casesOfOpenConflict.map(given => [given.name, given] as const))('the shared case: %s', async (_name, { local, otherSide, differs, becomes, isOver }) => {
  const { own, theirs } = await caseBodies({ local, remote: { ...otherSide, state: 'live' }, differs } as unknown as SameNoteCase);
  expect(isSameNote(own, theirs)).toBe(isOver);
  if (isOver) return;
  const found = apartFrom({ contentHash: local.token, hashChain: local.chain }, { contentHash: otherSide.token, hashChain: otherSide.chain }, 'new');
  expect(found && { token: found.contentHash, chain: found.hashChain }).toEqual(becomes);
});

describe('through the store', () => {
  let vault: JoinedVault;
  beforeEach(async () => { quickPasswords(); vault = await oldVault(); });
  afterEach(async () => { vi.restoreAllMocks(); await closeVault(); });

  const T = hash('T'), P = hash('P');
  const FILE = { id: ID(50), filename: 'theirs.png', mimeType: 'image/png', size: 3, extra: {} };
  const KINDS: [string, Partial<NoteBody>][] = [['the bin', { deleted: true, deletedAt: NOW }], ['a file', { attachments: [FILE] }], ['the text', { content: 'theirs' }]];

  const note = () => getDB().get(STORES.NOTES, ID(1)) as Promise<Note>;
  const state = () => getDB().get(STORES.SYNC_METADATA, `note:${ID(1)}`) as Promise<NoteSyncMetadata>;
  const there = (over: Partial<NoteBody>, chain = [T, P], keys = vault.keys) =>
    sealed(keys, noteBody({ id: ID(1), content: 'text', tags: [], contentHash: chain[0], hashChain: chain, ...over })).then(item => vault.server.plant(vault.account, item));
  const open = (text: string) => cryptoService.decryptText(JSON.parse(text), requireMasterKey());

  /** Version 1 left a conflict in which both sides have T, and the server's differs in this */
  async function oldConflict(theirs: Partial<NoteBody>): Promise<void> {
    await putRows({
      notes: [await oldNote(1, { text: 'text', contentHash: T, parentHash: P, hashChain: [T, P], serverHash: P })],
      states: [{
        noteId: ID(1), syncedAt: EARLIER, syncHash: '', serverVersion: 1, lastSyncStatus: 'conflict',
        conflictData: {
          noteId: ID(1), serverContent: await encrypt(theirs.content ?? 'text'), serverTags: [], serverModifiedAt: EARLIER, serverVersion: 1, serverAttachments: await Promise.all((theirs.attachments ?? []).map(async ({ id, filename, mimeType, size }) => ({ id, filename: await encrypt(filename), mimeType, size, data: id }))),
          serverPinned: false, serverContentHash: T, serverParentHash: P, serverHashChain: [T, P], detectedAt: EARLIER,
        },
      }],
    });
    await there(theirs);
  }
  /** Both sides are still to be chosen from, and neither has gone up over the other */
  async function waits(theirs: Partial<NoteBody>, { mine = 'text', other = theirs.content ?? 'text' } = {}): Promise<void> {
    expect(isInConflict(await state())).toBe(true);
    const { conflictData } = await state();
    const own = await note();
    expect([await open(own.content), own.deleted, own.attachments]).toEqual([mine, false, []]);
    expect([await open(conflictData!.serverContent), conflictData!.serverDeleted, conflictData!.serverAttachments.length])
      .toEqual([other, !!theirs.deleted, theirs.attachments?.length ?? 0]);
    expect([own.contentHash, ...own.hashChain!]).not.toContain(conflictData!.serverContentHash);
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: other, deleted: !!theirs.deleted });
  }
  /** How many files each version has, that the note's history holds */
  const filesInHistory = async () => (await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', ID(1))).map(({ attachments }) => attachments.length);
  const pullAll = async () => {
    await getDB().put(STORES.SEALED_SYNC, { ...await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice, cursor: '', lastFullPull: undefined } as never, 'device');
    await synced(vault);
  };
  /** The person disconnects this device, and connects it again */
  const reconnect = async () => {
    await syncRepository.clearAll();
    await connect(vault.account.apiKey, vault.account.endpoint);
  };
  const joined = async () => { expect(await join(PASSWORD)).toMatchObject({ state: 'joined' }); };
  /** Another device replaces the key, and keeps the items as they were */
  async function replaceKey(theirs: Partial<NoteBody>, chain = [T, P], content = theirs.content ?? 'text'): Promise<void> {
    Object.assign(vault.server.vaultOf(vault.account), {
      generation: 2, highest: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(PASSWORD, OTHER_SYNC_KEY, 2), keyUpdatedAt: 'later', items: new Map(),
    });
    vault.keys = await deriveSyncKeys(OTHER_SYNC_KEY);
    await there({ ...theirs, content }, chain);
  }

  describe.each(KINDS)('a conflict of version 1 over %s, in which both sides have one token', (_kind, theirs) => {
    /** What the history has to keep of the other side: nothing of a bin alone, as its text is in the note */
    const filesKept = theirs.attachments || theirs.content ? [theirs.attachments?.length ?? 0] : [];
    // Another device had what this one has, under the token of both, so it never knew the other side
    const wentOn = (content = 'like mine, later') => there({ content }, [token('T2'), T, P]);
    beforeEach(() => oldConflict(theirs));

    it('waits as this device joins, and as everything is pulled again', async () => {
      await joined();
      await waits(theirs);
      await pullAll();
      await waits(theirs);
    });

    it('waits after an edit here, made before this device joins', async () => {
      await noteService.updateNote(ID(1), { content: 'mine' });
      expect((await note()).hashChain).toContain(T);
      await joined();
      await pullAll();
      await waits(theirs, { mine: 'mine' });
    });

    it('and made after', async () => {
      await joined();
      await noteService.updateNote(ID(1), { content: 'mine' });
      await pullAll();
      await waits(theirs, { mine: 'mine' });
    });

    it('waits with what another device made of the other side since', async () => {
      await joined();
      await there({ ...theirs, content: 'theirs, later' }, [token('T2'), T, P]);
      await synced(vault);
      await waits(theirs, { other: 'theirs, later' });
    });

    it('waits as another device replaces the key and this one joins again', async () => {
      await joined();
      await replaceKey(theirs);
      await joined();
      await waits(theirs);
    });

    it.each<[string, () => Promise<unknown>]>([
      ['before it joined', reconnect],
      ['twice before it joined', async () => { await reconnect(); await reconnect(); }],
      ['before it joined, and the app is closed', async () => { await reconnect(); await reopen(); }],
      ['once joined', async () => { await joined(); await reconnect(); }],
    ])('waits if this device was disconnected %s', async (_when, leave) => {
      await leave();
      await joined();
      await waits(theirs);
      await pullAll();
      await waits(theirs);
    });

    it('keeps the other one\'s file through a clean-up while this device is disconnected', async () => {
      if (!theirs.attachments) return;
      await getDB().put(STORES.ATTACHMENTS, { id: FILE.id, encryptedData: 'x' } as never, FILE.id);
      await reconnect();
      await deleteUnreferencedAttachments([FILE.id]);
      expect(await getDB().getKey(STORES.ATTACHMENTS, FILE.id)).toBe(FILE.id);
    });

    it('waits if this device was disconnected, and the note then changed before it joins', async () => {
      await reconnect();
      await noteService.updateNote(ID(1), { content: 'mine' });
      await joined();
      await waits(theirs, { mine: 'mine' });
    });

    it.each<[string, () => Promise<unknown>]>([
      ['after it joined', async () => { await reconnect(); await joined(); await wentOn(); await synced(vault); }],
      ['before it joined', async () => { await reconnect(); await wentOn(); await joined(); }],
      ['while it was disconnected once more', async () => { await joined(); await reconnect(); await wentOn(); await joined(); }],
    ])('goes on, disconnected in between, with what another device made of this side %s, and the other one isn\'t gone without a trace', async (_when, arrive) => {
      await arrive();
      await waits({}, { other: 'like mine, later' });
      expect(await filesInHistory()).toEqual(filesKept);
    });

    it('isn\'t counted as a conflict that no screen shows, if the other device went on and this one is disconnected then', async () => {
      await joined();
      await wentOn();
      await synced(vault);
      await reconnect();
      expect(await state()).toMatchObject({ lastSyncStatus: 'pending', tokenOfTwo: T });
      expect(isInConflict(await state())).toBe(false);
      expect(await syncRepository.getConflictCount()).toBe(0);
      await joined();
      await waits({}, { other: 'like mine, later' });
    });

    it('once answered isn\'t asked again as this device is disconnected and joins', async () => {
      await joined();
      await resolveKeepMine(ID(1));
      await reconnect();
      await joined();
      expect(isInConflict(await state())).toBe(false);
      expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'text', deleted: false });
    });

    it('is over, disconnected, once a server takes this side by version 1', async () => {
      await reconnect();
      await syncRepository.updateNoteSyncMetadata(ID(1), { lastSyncStatus: 'synced' });
      await noteService.updateNote(ID(1), { content: 'mine' });
      await joined();
      expect(isInConflict(await state())).toBe(false);
      expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'mine' });
    });

    it('answered with both makes two notes, and isn\'t asked again', async () => {
      // The fake server has no such file, and without it nothing is kept of a side
      if (theirs.attachments) return;
      await joined();
      await resolveKeepBoth(ID(1));
      await synced(vault);
      await pullAll();
      expect(isInConflict(await state())).toBe(false);
      const notes = await getDB().getAll(STORES.NOTES) as Note[];
      expect((await Promise.all(notes.map(one => open(one.content)))).sort()).toEqual(['text', theirs.content ?? 'text']);
    });

    it('is over as the server comes to have this side, and the other one\'s file isn\'t gone without a trace', async () => {
      await joined();
      await there({}, [token('like mine'), P]);
      await synced(vault);
      expect(isInConflict(await state())).toBe(false);
      expect(await note()).toMatchObject({ deleted: false, contentHash: token('like mine'), needsSync: false });
      const history = await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', ID(1));
      if (theirs.attachments) expect(history.map(({ attachments }) => attachments.length)).toContain(1);
    });

    it('nor as it comes to have it under the other side\'s own token', async () => {
      await joined();
      await replaceKey({});
      await joined();
      expect(isInConflict(await state())).toBe(false);
      const history = await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', ID(1));
      if (theirs.attachments) expect(history.map(({ attachments }) => attachments.length)).toContain(1);
    });

    it.each<[string, () => Promise<unknown>]>([
      ['after this device joined', async () => { await joined(); await wentOn(); await synced(vault); }],
      ['before this device joins', async () => { await wentOn(); await joined(); }],
      ['and this device then joins again', async () => { await joined(); await replaceKey({}, [token('T2'), T, P], 'like mine, later'); await joined(); }],
    ])('goes on with what another device made of this side, %s, and the other one\'s file isn\'t gone without a trace', async (_when, arrive) => {
      await arrive();
      await waits({}, { other: 'like mine, later' });
      expect(await filesInHistory()).toEqual(filesKept);
      await pullAll();
      expect(await filesInHistory()).toEqual(filesKept);
    });

    it('nor as the server comes to have this side on top of that token', async () => {
      await joined();
      await there({}, [token('like mine'), T, P]);
      await synced(vault);
      expect(isInConflict(await state())).toBe(false);
      expect(await filesInHistory()).toEqual(filesKept);
    });

    it.each([['', async () => {}], [' and disconnected', reconnect]])('goes on with what another device made of this side, once the person has chosen the other one%s, and that one\'s file isn\'t gone without a trace', async (_what, then) => {
      await joined();
      await resolveKeepServer(ID(1));
      await synced(vault);
      expect(await note()).toMatchObject({ contentHash: T, needsSync: false, deleted: !!theirs.deleted });
      const before = await filesInHistory();
      await then();
      await wentOn();
      if (!await syncRepository.isJoined()) await joined();
      await synced(vault);
      expect(await open((await note()).content)).toBe('like mine, later');
      expect(isInConflict(await state())).toBe(false);
      const kept = [...before, ...filesKept];
      expect(await filesInHistory()).toEqual(expect.arrayContaining(kept));
      expect(await filesInHistory()).toHaveLength(kept.length);
    });

    it('nor as another device deletes the note on top of that token', async () => {
      await joined();
      vault.server.plant(vault.account, await sealedDeletion(vault.keys, ID(1), [token('D'), T, P]));
      await synced(vault);
      expect((await state()).conflictData).toMatchObject({ serverContentHash: token('D'), serverDeletedAt: expect.any(String) });
      expect(await filesInHistory()).toEqual(filesKept);
    });

    it.each([
      ['answered once joined', async () => { await joined(); await resolveKeepMine(ID(1)); }],
      ['answered once joined, and the app is closed', async () => { await joined(); await resolveKeepMine(ID(1)); await reopen(); }],
      ['answered under version 1, before it joins', async () => { await resolveKeepMine(ID(1)); await joined(); }],
      ['answered, and it joins again before that is sent', async () => { await joined(); await resolveKeepMine(ID(1)); await replaceKey(theirs); await joined(); }],
    ])('%s with this side, that goes up and nobody is asked again', async (_when, answer) => {
      await answer();
      await synced(vault);
      await pullAll();
      expect(isInConflict(await state())).toBe(false);
      expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'text', deleted: false });
      expect((await serverBody(vault, 'note', ID(1)))!.hashChain).toContain(T);
    });
  });

  it.each(rules.casesOfReplacedSide.map(given => [given.name, given] as const))('the shared case of a side that is replaced: %s', async (_name, given) => {
    await joined();
    const chainOf = (names: string[]) => names.map(name => token(name));
    const text = given.contentsIn === 'note' ? 'mine' : 'the other side';
    const mine = await oldNote(1, { text: 'mine', needsSync: true });
    await putRows({ notes: [{ ...mine, contentHash: token('mine'), parentHash: token('t1'), hashChain: chainOf(['mine', 't1']) }] });
    await getDB().put(STORES.SYNC_METADATA, {
      noteId: ID(1), syncedAt: EARLIER, syncHash: '', serverVersion: 1, tokenOfTwo: given.stoodForTwo ? token(given.otherSide) : undefined,
      ...conflictState(ID(1), await asServerSide({ ...mine, content: await encrypt(text), deleted: true, deletedAt: NOW, contentHash: token(given.otherSide), hashChain: chainOf([given.otherSide, 't1']) }, requireMasterKey(), true)),
    } as NoteSyncMetadata, `note:${ID(1)}`);
    if (given.contentsIn === 'history') {
      await getDB().put(STORES.NOTE_VERSIONS, {
        versionKey: ID(70), noteId: ID(1), version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt(text), tags: mine.tags, attachments: [],
        syntaxLanguage: mine.syntaxLanguage, wordWrap: mine.wordWrap, reason: 'sync', contentHash: token('v'),
      });
    }
    await there({ content: given.contentsIn === 'remote' ? text : 'the server\'s' }, chainOf(given.remote.chain));
    await synced(vault);

    expect(await open((await state()).conflictData!.serverContent)).toBe(given.contentsIn === 'remote' ? text : 'the server\'s');
    const versions = await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', ID(1));
    expect(await Promise.all(versions.map(({ content }) => open(content)))).toEqual(given.isKept || given.contentsIn === 'history' ? [text] : []);
    if (given.isKept && given.remote.chain.includes(given.otherSide)) expect(chainOf(given.remote.chain)).not.toContain(versions[0].contentHash);
  });

  it('a conflict of version 1 whose sides don\'t differ is none once this device has joined', async () => {
    await oldConflict({});
    await joined();
    expect(isInConflict(await state())).toBe(false);
  });

  describe.each([['once', ['typed']], ['twice', ['typing', 'typed']]])('text that is saved %s over a pulled copy', (_times, texts) => {
    const pulled = { content: 'pulled' };
    const CHAIN = [token('pulled'), T, P];
    beforeEach(async () => {
      await putRows({ notes: [await oldNote(1, { text: 'before', contentHash: T, parentHash: P, hashChain: [T, P] })] });
      await there({ content: 'before' });
    });
    /** A sync has just brought it, and the server knows the note's token as the one that it has */
    const pull = async () => { await joined(); await there(pulled, CHAIN); await synced(vault); };
    const type = async () => {
      await raiseConflictWithStoredNote(ID(1));
      for (const content of texts) await noteService.updateNote(ID(1), { content });
    };

    it.each<[string, () => Promise<unknown>]>([
      ['as everything is pulled again', pullAll],
      ['as another device replaces the key and this one joins again', async () => { await replaceKey(pulled, CHAIN); await joined(); }],
      ['as this device is disconnected and joins again', async () => { await reconnect(); await joined(); }],
    ])('waits with that, %s', async (_when, then) => {
      await pull();
      await type();
      await waits(pulled, { mine: 'typed' });
      await then();
      await waits(pulled, { mine: 'typed' });
      expect(await textsOnServer(vault, ID(1))).not.toContain('typed');
      expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    });

    it('waits with that if it was typed before this device joined, and it was disconnected then', async () => {
      await type();
      await reconnect();
      await joined();
      await waits({ content: 'before' }, { mine: 'typed' });
    });
  });
});
