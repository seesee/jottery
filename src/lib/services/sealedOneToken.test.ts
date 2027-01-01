/**
 * The other side of an open conflict has a token that is neither this side's nor in its chain
 * (docs/sync-protocol.md, "The same note on both sides"). Version 1 could leave both with one, and
 * then a sync ended the conflict with nobody asked, and one side was gone without a trace.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import rules from '../../../docs/sync-rules-fixture.json';
import { quickPasswords } from '../../test/movingVault';
import { hash, oldNote, oldVault, putRows, reopen, wrappedFor } from '../../test/oldVault';
import { caseBodies, type SameNoteCase } from '../../test/sameNote';
import { closeVault, EARLIER, encrypt, ID, noteBody, NOW, sealed, serverBody, synced, textsOnServer, token, type JoinedVault } from '../../test/sealedVault';
import { OTHER_KEY_ID, OTHER_SYNC_KEY, PASSWORD } from '../../test/secrets';
import type { Note, NoteSyncMetadata, SealedDevice } from '../types';
import { apartFrom } from './chain';
import { raiseConflictWithStoredNote, resolveKeepMine } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import { isSameNote } from './pullRules';
import type { NoteBody } from './sealedBody';
import { deriveSyncKeys } from './sealedFormat';
import { join } from './sealedJoin';
import { syncSealed } from './sealedSync';
import { isInConflict } from './syncRepository';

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
  const KINDS: [string, Partial<NoteBody>][] = [['the bin', { deleted: true, deletedAt: NOW }], ['a file', { attachments: [FILE] }]];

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
          noteId: ID(1), serverContent: await encrypt('text'), serverTags: [], serverModifiedAt: EARLIER, serverVersion: 1, serverAttachments: await Promise.all((theirs.attachments ?? []).map(async ({ id, filename, mimeType, size }) => ({ id, filename: await encrypt(filename), mimeType, size, data: id }))),
          serverPinned: false, serverContentHash: T, serverParentHash: P, serverHashChain: [T, P], detectedAt: EARLIER,
        },
      }],
    });
    await there(theirs);
  }
  /** Both sides are still to be chosen from, and neither has gone up over the other */
  async function waits(theirs: Partial<NoteBody>, { mine = 'text', other = 'text' } = {}): Promise<void> {
    expect(isInConflict(await state())).toBe(true);
    const { conflictData } = await state();
    const own = await note();
    expect([await open(own.content), own.deleted, own.attachments]).toEqual([mine, false, []]);
    expect([await open(conflictData!.serverContent), conflictData!.serverDeleted, conflictData!.serverAttachments.length])
      .toEqual([other, !!theirs.deleted, theirs.attachments?.length ?? 0]);
    expect([own.contentHash, ...own.hashChain!]).not.toContain(conflictData!.serverContentHash);
    expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: other, deleted: !!theirs.deleted });
  }
  const pullAll = async () => {
    await getDB().put(STORES.SEALED_SYNC, { ...await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice, cursor: '', lastFullPull: undefined } as never, 'device');
    await synced(vault);
  };
  const joined = async () => { expect(await join(PASSWORD)).toMatchObject({ state: 'joined' }); };
  /** Another device replaces the key, and keeps the items as they were */
  async function replaceKey(theirs: Partial<NoteBody>, chain = [T, P], content = 'text'): Promise<void> {
    Object.assign(vault.server.vaultOf(vault.account), {
      generation: 2, highest: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(PASSWORD, OTHER_SYNC_KEY, 2), keyUpdatedAt: 'later', items: new Map(),
    });
    vault.keys = await deriveSyncKeys(OTHER_SYNC_KEY);
    await there({ ...theirs, content }, chain);
  }

  describe.each(KINDS)('a conflict of version 1 over %s, in which both sides have one token', (_kind, theirs) => {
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

  it('a conflict of version 1 whose sides don\'t differ is none once this device has joined', async () => {
    await oldConflict({});
    await joined();
    expect(isInConflict(await state())).toBe(false);
  });

  it('text that is saved over a pulled copy waits with that, also as this device joins again', async () => {
    await putRows({ notes: [await oldNote(1, { text: 'pulled', contentHash: T, parentHash: P, hashChain: [T, P] })] });
    await there({ content: 'pulled' });
    await joined();
    await raiseConflictWithStoredNote(ID(1));
    await noteService.updateNote(ID(1), { content: 'typed' });
    await pullAll();
    await waits({}, { mine: 'typed', other: 'pulled' });
    await replaceKey({}, [T, P], 'pulled');
    await joined();
    await waits({}, { mine: 'typed', other: 'pulled' });
    expect(await textsOnServer(vault, ID(1))).not.toContain('typed');
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
  });
});
