/** The first sync after a vault was restored from a backup and has joined again */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import {
  closeVault, EARLIER, ID, joinedVault, noteBody, pushes, restoredInto, sealed, sealedDeletion, synced, token, versionBody, type JoinedVault,
} from '../../test/sealedVault';
import type { Note, NoteVersion } from '../types';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';

let vault: JoinedVault;
beforeEach(async () => {
  vault = await joinedVault();
  for (const level of ['log', 'warn'] as const) vi.spyOn(console, level).mockImplementation(() => {});
});
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
});

const versionsOf = (noteId: string): Promise<NoteVersion[]> => getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', noteId);
const numbersOf = async (noteId: string) => Object.fromEntries((await versionsOf(noteId)).map(({ versionKey, version }) => [versionKey, version]));
const textsOf = async (noteId: string) => Promise.all((await versionsOf(noteId)).map(({ content }) => cryptoService.decryptText(JSON.parse(content), requireMasterKey())));

it('gives a version the number again that the account has for it', async () => {
  vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ version: 4, hashChain: [token('head'), token('b'), token('a')] })));
  for (const [key, name] of [[ID(31), 'a'], [ID(32), 'b']]) {
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ versionKey: key, version: 3, content: name, contentHash: token(name) })));
  }
  await synced(vault);
  expect(await numbersOf(ID(1))).toEqual({ [ID(31)]: 3, [ID(32)]: 3 });

  await restoredInto(vault.account);
  expect(await numbersOf(ID(1))).not.toEqual({ [ID(31)]: 3, [ID(32)]: 3 });
  await synced(vault);
  expect(await numbersOf(ID(1))).toEqual({ [ID(31)]: 3, [ID(32)]: 3 });

  const before = await versionsOf(ID(1));
  vault.server.requests = [];
  await synced(vault);
  expect(pushes(vault)).toEqual([]);
  expect(await versionsOf(ID(1))).toEqual(before);
});

/** A note of an account, restored into another one that has something else under its id */
async function intoAnother(theirs: (id: string) => Promise<Parameters<JoinedVault['server']['plant']>[1]>): Promise<Note> {
  const note = await noteService.createNote('only ever on another account');
  await synced(vault);
  const account = vault.server.account();
  await restoredInto(account);
  vault = { ...vault, account };
  vault.server.plant(account, await theirs(note.id));
  return note;
}

it('says of no state that the server lost it, if no server is known to have had it', async () => {
  const { id } = await intoAnother(async noteId => sealed(vault.keys, noteBody({ id: noteId, content: 'this account\'s', hashChain: [token('stranger')] })));
  expect((await synced(vault)).lostByServer).toEqual([]);
  expect((await noteService.getNote(id))?.content).toBe('this account\'s');
  expect(await textsOf(id)).toContain('only ever on another account');
});

it('nor of one that a deletion puts in the bin', async () => {
  const { id } = await intoAnother(noteId => sealedDeletion(vault.keys, noteId, [token('stranger')]));
  expect((await synced(vault)).lostByServer).toEqual([]);
  expect(await getDB().get(STORES.NOTES, id)).toMatchObject({ deleted: true, deletionHeld: true });
});

it('but says so of what this account had, though it was restored before', async () => {
  const { id } = await noteService.createNote('an hour of work');
  await synced(vault);
  await restoredInto(vault.account);
  await synced(vault);
  vault.server.vaultOf(vault.account).items.delete(`note ${id}`);
  vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id, createdAt: EARLIER, hashChain: [token('stranger')] })));
  expect((await synced(vault)).lostByServer).toEqual([id]);
});
