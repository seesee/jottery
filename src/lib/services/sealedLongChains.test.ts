/**
 * Notes that were changed so often that their chains were cut, met by a device that was away.
 * The server loses nothing here, so no sync may say that it did.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  closeVault, ID, joinedVault, noteBody, pushes, sealed, sealedDeletion, serverBody, synced, token, type JoinedVault,
} from '../../test/sealedVault';
import type { Note, NoteVersion } from '../types';
import { extendChain, placeOn, type ChainItem } from './chain';
import { attachmentService } from './attachmentService';
import { getConflictInfo, resolveKeepMine, resolveKeepServer } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import type { NoteBody } from './sealedBody';
import { syncSealed } from './sealedSync';
import { isInConflict, syncRepository } from './syncRepository';

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
});

const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const versionsOf = (noteId: string): Promise<NoteVersion[]> => getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', noteId);
const textOf = async (id: string) => (await noteService.getNote(id))?.content;
const textsOf = async (id: string) => Promise.all((await versionsOf(id)).map(({ content }) => cryptoService.decryptText(JSON.parse(content), requireMasterKey())));

/** Another device with the app, as far as chains go: it saves, and syncs as the server allows */
class Device {
  private static made = 0;
  item: ChainItem;
  text: string;
  private isUnsent = false;

  constructor(private id: string, { item, text }: Pick<Device, 'item' | 'text'>) {
    this.item = item;
    this.text = text;
  }

  static async of(id: string): Promise<Device> {
    const { contentHash, parentHash, hashChain, content } = (await serverBody<'note'>(vault, 'note', id))!;
    return new Device(id, { item: { contentHash, parentHash, hashChain, acceptedToken: contentHash }, text: content });
  }

  private newToken = () => token(`t${++Device.made}`);

  save(times = 1): void {
    for (let n = 0; n < times; n++) this.item = { ...this.item, ...extendChain(this.item, this.newToken()) };
    this.text = `text ${Device.made}`;
    this.isUnsent = true;
  }

  /** @returns Whether the note is still there */
  async sync(choice: 'mine' | 'theirs' = 'mine'): Promise<boolean> {
    const head = (await serverBody<'note' | 'deletion'>(vault, 'note', this.id))!;
    const isBehind = !this.item.hashChain!.includes(head.contentHash);
    if (head.type === 'deletion') {
      if (!this.isUnsent) return false;
      if (isBehind) this.item = { ...placeOn(this.item, head.hashChain, this.newToken()), acceptedToken: head.contentHash };
    } else if (isBehind || !this.isUnsent) {
      if (!this.isUnsent || choice === 'theirs') {
        this.item = { contentHash: head.contentHash, parentHash: head.parentHash, hashChain: head.hashChain, acceptedToken: head.contentHash };
        this.text = head.content;
        this.isUnsent = false;
        return true;
      }
      this.item = { ...placeOn(this.item, head.hashChain, this.newToken()), acceptedToken: head.contentHash };
    }
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: this.id, content: this.text, hashChain: [...this.item.hashChain!] })));
    this.item = { ...this.item, acceptedToken: this.item.contentHash };
    this.isUnsent = false;
    return true;
  }

  async deleteForGood(): Promise<void> {
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, this.id, extendChain(this.item, this.newToken()).hashChain));
  }
}

/** A note that both have, and that this device has changed before it was switched off */
async function away(): Promise<{ note: Note; other: Device }> {
  const attachment = await attachmentService.addAttachment(new File(['x'], 'a.txt', { type: 'text/plain' }));
  const { id } = await noteService.createNote('first', [], { attachments: [attachment] });
  await synced(vault);
  await noteService.updateNote(id, { content: 'second' });
  await noteService.updateNote(id, { content: 'as it was here' });
  await synced(vault);
  vault.server.requests = [];
  return { note: (await noteOf(id))!, other: await Device.of(id) };
}

describe('three sittings of 20 saves elsewhere, with a sync after each,', () => {
  async function sittings(): Promise<{ note: Note; other: Device; own: NoteBody; versions: NoteVersion[] }> {
    const { note, other } = await away();
    const own = (await serverBody<'note'>(vault, 'note', note.id))!;
    for (let n = 0; n < 3; n++) {
      other.save(20);
      await other.sync();
    }
    expect(other.item.hashChain).toHaveLength(50);
    expect(other.item.hashChain).not.toContain(note.contentHash);
    return { note, other, own, versions: await versionsOf(note.id) };
  }

  it('are taken, and what was here goes into the history of this device only', async () => {
    const { note, other, versions } = await sittings();
    const outcome = await synced(vault);
    expect(outcome).toMatchObject({ lostByServer: [], conflictNoteIds: [] });
    expect(await noteOf(note.id)).toMatchObject({ contentHash: other.item.contentHash, needsSync: false });
    expect(await textOf(note.id)).toBe(other.text);
    expect(await textsOf(note.id)).toContain('as it was here');
    const added = (await versionsOf(note.id)).filter(({ versionKey }) => !versions.some(version => version.versionKey === versionKey));
    expect(added.map(({ versionKey }) => versionKey)).toEqual([expect.stringMatching(new RegExp(`^${note.id}:local:.`))]);
    expect(pushes(vault)).toEqual([]);
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });

  it('need no copy if the text is the same', async () => {
    const { note, other, own, versions } = await sittings();
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ ...own, pinned: true, hashChain: [...other.item.hashChain!] })));
    expect((await synced(vault)).lostByServer).toEqual([]);
    expect(await noteOf(note.id)).toMatchObject({ pinned: true });
    expect(await versionsOf(note.id)).toHaveLength(versions.length);
  });

  it.each([false, true])('and then a deletion put the note in the bin, with its history (already binned here: %s)', async isBinned => {
    const { note, other, versions } = await sittings();
    if (isBinned) await noteService.deleteNote(note.id);
    await other.deleteForGood();
    expect(await synced(vault)).toMatchObject({ lostByServer: [], heldDeletions: 0, changedNoteIds: [note.id] });
    expect(await noteOf(note.id)).toMatchObject({ deleted: true, deletionHeld: true, needsSync: false });
    expect(await textOf(note.id)).toBe('as it was here');
    expect(await versionsOf(note.id)).toHaveLength(versions.length);
    // The deletion stands: nothing is sent against it
    vault.server.requests = [];
    await synced(vault);
    expect(pushes(vault)).toEqual([]);
  });
});

it('a deletion that is sent again, after the note came back and was changed more often than a chain holds, takes nothing', async () => {
  const { note, other } = await away();
  other.save(60);
  await other.sync();
  await synced(vault);
  await other.deleteForGood();
  const deletion = vault.server.held(vault.account, 'note', note.id)!;
  await noteService.updateNote(note.id, { content: 'still needed' });
  await synced(vault);
  for (let sitting = 0; sitting < 3; sitting++) {
    for (let save = 0; save < 20; save++) await noteService.updateNote(note.id, { content: `save ${sitting} ${save}` });
    await synced(vault);
  }
  const versions = await versionsOf(note.id);
  vault.server.plant(vault.account, deletion);
  await synced(vault);
  expect(await noteOf(note.id)).toMatchObject({ deleted: true, deletionHeld: true });
  expect(await textOf(note.id)).toBe('save 2 19');
  expect(await versionsOf(note.id)).toHaveLength(versions.length);
});

it.each([[3, 'its chain is short'], [48, 'it knows older states of this device\'s, though its chain is full']])('a server that was put back is found out (%i newer states, so %s)', async later => {
  const { note } = await away();
  const old = note.hashChain!.slice(1);
  expect(old.length).toBeGreaterThanOrEqual(2);
  vault.server.plant(vault.account, await sealed(vault.keys, noteBody({
    id: note.id, hashChain: [...Array.from({ length: later }, (_, n) => token(`later ${n}`)), ...old].slice(0, 50),
  })));
  expect((await synced(vault)).lostByServer).toEqual([note.id]);
});

it('a conflict that was settled elsewhere keeps an old token at the end of a chain that was cut, and nothing is lost', async () => {
  const { id } = await noteService.createNote('first');
  await synced(vault);
  const [sleeper, busy] = [await Device.of(id), await Device.of(id)];
  // The sleeper has the first state only. This device and the busy one go on
  await noteService.updateNote(id, { content: 'as it was here' });
  await synced(vault);
  await busy.sync();
  for (let n = 0; n < 3; n++) {
    busy.save(20);
    await busy.sync();
  }
  const first = sleeper.item.contentHash!;
  sleeper.save();
  await sleeper.sync('mine');
  expect(sleeper.item.hashChain!.indexOf(first)).toBe(49);
  expect((await noteOf(id))!.hashChain).toContain(first);
  expect((await synced(vault)).lostByServer).toEqual([]);
  expect(await textsOf(id)).toContain('as it was here');
});

describe('a save that went up without an answer is in the chain that comes back, though the state before it is cut off', () => {
  /** The note was put in the bin here, others went on from that, and a third device settled a conflict on top of it */
  async function binnedUnanswered(saves: number): Promise<{ note: Note; sleeper: Device }> {
    const { id } = await noteService.createNote('first');
    await synced(vault);
    const sleeper = await Device.of(id);
    for (const content of ['second', 'as it was here']) await noteService.updateNote(id, { content });
    await synced(vault);
    const accepted = (await noteOf(id))!.contentHash!;
    await noteService.deleteNote(id);
    vault.server.after = async ({ path }) => { if (path === '/api/v2/sync/push') throw new TypeError('lost'); return undefined; };
    vault.server.before = async ({ path }) => path === '/api/v2/sync/pull' ? new Response('{}', { status: 500 }) : undefined;
    await syncSealed(vault.account);
    vault.server.before = vault.server.after = undefined;
    const note = (await noteOf(id))!;
    expect(note).toMatchObject({ needsSync: true, onlyBinned: true, serverHash: accepted });

    const other = await Device.of(id);
    expect(other.item.contentHash).toBe(note.contentHash);
    other.save(saves);
    await other.sync();
    sleeper.save();
    await sleeper.sync('mine');
    return { note, sleeper };
  }

  it('so nothing was lost if that is taken', async () => {
    const { note, sleeper } = await binnedUnanswered(47);
    expect(sleeper.item.hashChain!.indexOf(note.contentHash!)).toBe(48);
    expect(sleeper.item.hashChain).not.toContain(note.serverHash);
    expect((await synced(vault)).lostByServer).toEqual([]);
    expect(await textOf(note.id)).toBe(sleeper.text);
  });

  it('nor if it was then deleted for good, which goes ahead', async () => {
    const { note, sleeper } = await binnedUnanswered(47);
    await sleeper.deleteForGood();
    const { hashChain } = (await serverBody<'deletion'>(vault, 'note', note.id))!;
    expect(hashChain.indexOf(note.contentHash!)).toBe(49);
    expect(await synced(vault)).toMatchObject({ lostByServer: [], heldDeletions: 0 });
    expect(await noteOf(note.id)).toBeUndefined();
  });
});

/** The same numbers for the same seed */
function random(seed: number): () => number {
  let state = seed;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
}

it('a note keeps the chain that it went up with, when more was saved during the last push than a chain holds', async () => {
  const note = await noteService.createNote('base');
  await synced(vault);
  await noteService.updateNote(note.id, { content: 'edit' });
  vault.server.after = async ({ path }) => {
    if (path !== '/api/v2/sync/push') return undefined;
    vault.server.after = undefined;
    for (let save = 0; save < 60; save++) await noteService.updateNote(note.id, { content: `save ${save}` });
    return undefined;
  };
  await synced(vault);
  await synced(vault);
  expect((await noteOf(note.id))!.hashChain).toEqual((await serverBody(vault, 'note', note.id))!.hashChain);
});

const SEEDS = Number(process.env.SEEDS ?? 60);
const FROM = Number(process.env.FROM ?? 1);

it('three devices that save, settle and sync at random are never told that something was lost', async () => {
  let cuts = 0;
  let conflicts = 0;
  for (let seed = FROM; seed < FROM + SEEDS; seed++) {
    if (seed > FROM) {
      await closeVault();
      vault = await joinedVault();
    }
    const next = random(seed);
    const upTo = (count: number) => Math.floor(next() * count);
    const id = ID(1);
    const log: string[] = [];
    await noteService.createNote('first', [], { id });
    await synced(vault);
    const others = [await Device.of(id), await Device.of(id)];
    let isGone = false;
    for (let step = 0; step < 14 && !isGone; step++) {
      const who = upTo(3);
      const label = () => `seed ${seed}: ${log.join(', ')}`;
      if (who < 2) {
        const [saves, choice] = [[0, 1, 20, 45, 60][upTo(5)], next() < 0.7 ? 'mine' as const : 'theirs' as const];
        log.push(`${'ab'[who]} saves ${saves}`);
        if (saves) others[who].save(saves);
        if (next() < 0.8) {
          log.push(`${'ab'[who]} syncs, ${choice}`);
          await others[who].sync(choice);
        }
        if (step > 10 && next() < 0.3 && await others[who].sync(choice)) {
          log.push(`${'ab'[who]} deletes`);
          await others[who].deleteForGood();
          isGone = true;
        }
      } else {
        const saves = [0, 1, 3][upTo(3)];
        log.push(`here ${saves}`);
        for (let n = 0; n < saves && await noteOf(id); n++) await noteService.updateNote(id, { content: `here ${step}.${n}` });
      }
      if (next() < 0.4 || isGone) {
        log.push('sync');
        const before = await noteOf(id);
        const outcome = await synced(vault);
        expect(outcome.lostByServer, label()).toEqual([]);
        const head = await serverBody<'note' | 'deletion'>(vault, 'note', id);
        if (before && !before.needsSync && !head!.hashChain.includes(before.contentHash!)) cuts++;
        if (isInConflict(await syncRepository.getNoteSyncMetadata(id))) {
          conflicts++;
          const info = await getConflictInfo(id);
          await (next() < 0.7 ? resolveKeepMine : resolveKeepServer)(id, info!.side);
          log.push('settled');
          expect((await synced(vault)).lostByServer, label()).toEqual([]);
        }
        const [here, there] = [await noteOf(id), await serverBody<'note' | 'deletion'>(vault, 'note', id)];
        if (here) expect(here, label()).toMatchObject({ contentHash: there!.contentHash, needsSync: false });
        else expect(there!.type, label()).toBe('deletion');
      }
    }
  }
  // It is about these, so there have to be some
  expect(cuts).toBeGreaterThan(SEEDS / 10);
  expect(conflicts).toBeGreaterThan(SEEDS / 10);
}, 600_000);
