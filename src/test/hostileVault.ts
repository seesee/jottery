/**
 * A vault and a server with something of each kind that a hostile server could spoil, and what has
 * to be true of them whatever it does. Every text, tag and name in it holds `MARK`, so that one that
 * gets out can be found wherever it went.
 */
import { get } from 'svelte/store';
import { expect, vi } from 'vitest';
import { attachmentService } from '../lib/services/attachmentService';
import { getDB, STORES } from '../lib/services/db';
import { noteService } from '../lib/services/noteService';
import * as savedSearches from '../lib/services/savedSearchRepository';
import type { Body } from '../lib/services/sealedBody';
import { fileFrom, openSealed, sealFile } from '../lib/services/sealedItems';
import type { SealedOutcome } from '../lib/services/sealedRun';
import { alone } from '../lib/services/sealedSync';
import { sentKey } from '../lib/services/syncRepository';
import { isLocked } from '../lib/stores/appStore';
import type { Attachment, DeletionRecord, NoteVersion, SealedItem } from '../lib/types';
import { cryptoService, decryptStringArray } from '../lib/services/crypto';
import { requireMasterKey } from '../lib/services/keyManager';
import { base64ToArrayBuffer } from '../lib/utils/base64';
import { createSaveQueue, EditorSession, stateOf } from '../lib/utils/editorSession';
import { registerPendingSave } from '../lib/utils/pendingSave';
import { everything } from './busyVault';
import type { FakeRequest } from './fakeSealedServer';
import type { WireItem } from './sealedAcceptance';
import { putSealed } from './sealedRecords';
import {
  closeVault, EARLIER, ID, joinedVault, noteBody, searchBody, sealed, sealedDeletion, synced, SYNC_KEY, token, versionBody, type JoinedVault,
} from './sealedVault';

export const MARK = 'zq-mark-7';
const marked = (text: string) => `${text} ${MARK}`;

const NAMES = [
  'clean', 'edited', 'binned', 'held', 'conflict', 'deleted', 'undone', 'history', 'changedThere', 'awaiting', 'typing', 'fresh', 'newThere',
] as const;
export type Name = typeof NAMES[number];
export const at = (name: Name) => ID(100 + NAMES.indexOf(name));
export const VERSION_THERE = ID(200);
export const SEARCH_THERE = ID(201);

export interface HostileVault extends JoinedVault {
  /** Genuine items that the server once had, or has, by names of the test's own */
  old: Record<'clean' | 'edited' | 'binned' | 'held' | 'conflict' | 'search' | 'undoneDeletion', WireItem>;
  ids: { search: string; version: string; hereFile: string; awaitedFile: string; freshFile: string };
  /** What was in the vault before the server turned */
  before: Look;
  /** The text in the open editor, once that shows what the sync stored */
  inEditor: () => Promise<string>;
  /** Every note, version and search that somebody wrote, as `contentsOf` tells them */
  written: Set<string>;
}

const file = (name: string) => attachmentService.addAttachment(new File([`bytes ${marked(name)}`], `${marked(name)}.txt`, { type: 'text/plain' }));
const open = (text: string) => cryptoService.decryptText(JSON.parse(text), requireMasterKey());
const openTags = (tags: string[]) => tags.length === 1 && tags[0].startsWith('{') ? decryptStringArray(JSON.parse(tags[0]), requireMasterKey()) : Promise.resolve(tags);

let stopTyping = () => {};
let printed: unknown[][] = [];

export async function arrange(): Promise<HostileVault> {
  const vault = await joinedVault();
  const { account, server, keys } = vault;
  isLocked.set(false);
  printed = [];
  for (const level of ['log', 'info', 'debug', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation((...args) => { printed.push(args); });
  const plant = async (item: WireItem | Promise<WireItem>) => server.plant(account, await item);
  const there = (kind: string, id: string) => server.held(account, kind, id)!;

  // What both sides have, and what the server had before that
  const hereFile = await file('here');
  await noteService.createNote(marked('clean at first'), [marked('tag')], { id: at('clean'), attachments: [hereFile], pinned: true, color: 'red' });
  for (const name of ['edited', 'binned', 'held', 'conflict', 'deleted', 'undone', 'history', 'changedThere', 'typing'] as const) {
    await noteService.createNote(marked(name), [marked(`${name} tag`)], { id: at(name) });
  }
  const search = await savedSearches.create(marked('search at first'), marked('query'));
  await synced(vault);
  const oldNotes = Object.fromEntries((['clean', 'edited', 'binned', 'held', 'conflict'] as const).map(name => [name, there('note', at(name))]));
  const old = { ...oldNotes, search: there('search', search.id) } as HostileVault['old'];
  const heldBefore = (await getDB().get(STORES.NOTES, at('held')))!.contentHash!;
  await noteService.updateNote(at('clean'), { content: marked('clean') });
  await noteService.updateNote(at('held'), { content: marked('held later') });
  await noteService.updateNote(at('history'), { content: marked('history later') });
  await noteService.keepClosingVersion(at('history'));
  await savedSearches.update(search.id, { name: marked('search') });
  await noteService.deleteNote(at('binned'));
  await synced(vault);

  // A deletion since undone, one that is held here, a conflict that waits, and a file that isn't there yet
  const chainOf = async (name: Name) => (await getDB().get(STORES.NOTES, at(name)))!.hashChain as string[];
  const undoneChain = [token('gone'), ...await chainOf('undone')];
  old.undoneDeletion = await sealedDeletion(keys, at('undone'), undoneChain);
  await plant(old.undoneDeletion);
  await plant(sealed(keys, noteBody({ id: at('undone'), content: marked('undone and back'), tags: [marked('tag')], hashChain: [token('back'), ...undoneChain] })));
  await plant(sealedDeletion(keys, at('held'), [token('held'), heldBefore])); // By a device that didn't know the last change
  await plant(sealed(keys, noteBody({ id: at('conflict'), content: marked('conflict there'), tags: [], hashChain: [token('c'), ...await chainOf('conflict')] })));
  await noteService.updateNote(at('conflict'), { content: marked('conflict here') });
  const awaited = await file('awaited');
  const awaitedBytes = await sealFile(awaited.id, (await getDB().get(STORES.ATTACHMENTS, awaited.id))!, keys);
  await getDB().delete(STORES.ATTACHMENTS, awaited.id);
  const named = { id: awaited.id, filename: `${marked('awaited')}.txt`, mimeType: 'text/plain', size: 10, createdAt: EARLIER, extra: {} };
  const awaiting = await sealed(keys, noteBody({ id: at('awaiting'), content: marked('awaiting'), tags: [], attachments: [named], hashChain: [token('w')] }));
  await plant(awaiting);
  await synced(vault);

  // What each side has yet to give the other
  server.vaultOf(account).blobs.set(awaited.id, awaitedBytes);
  await plant(awaiting);
  await plant(sealed(keys, noteBody({ id: at('changedThere'), content: marked('changed there'), tags: [marked('t')], hashChain: [token('t'), ...await chainOf('changedThere')] })));
  await plant(sealed(keys, noteBody({ id: at('newThere'), content: marked('new there'), tags: [marked('n')], hashChain: [token('n')] })));
  await plant(sealed(keys, versionBody({ versionKey: VERSION_THERE, noteId: at('newThere'), content: marked('older there'), contentHash: token('o') })));
  await plant(sealed(keys, searchBody({ id: SEARCH_THERE, name: marked('search there'), query: marked('q') })));
  await noteService.updateNote(at('edited'), { content: marked('edited here'), tags: [marked('edited tag')] });
  const freshFile = await file('fresh');
  await noteService.createNote(marked('fresh'), [marked('fresh tag')], { id: at('fresh'), attachments: [freshFile] });
  await noteService.permanentlyDeleteNote(at('deleted'));
  const [version] = await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', at('history')) as NoteVersion[];
  await putSealed({ [sentKey('version', version.versionKey)]: undefined });
  await savedSearches.update(search.id, { name: marked('search changed') });

  const shown = (await noteService.getNote(at('typing')))!;
  let held = { ...stateOf(shown), content: marked('typed and not saved') };
  const session = new EditorSession(shown, { read: () => held, write: state => { held = state; } });
  const queue = createSaveQueue();
  stopTyping = registerPendingSave(async () => { await queue(() => session.save()); });

  const before = await look();
  const written = new Set<string>();
  for (const note of before.notes.values()) {
    written.add(JSON.stringify(note));
    written.add(JSON.stringify(versionLook(note.id, note.content, note.tags, note.files))); // Kept in its history
  }
  written.add(JSON.stringify({ ...before.notes.get(at('typing'))!, content: held.content }));
  for (const { item } of server.vaultOf(account).items.values()) written.add(contentsOf(await bodyOf(vault, item)));
  for (const item of Object.values(old)) written.add(contentsOf(await bodyOf(vault, item)));
  for (const each of [...before.versions.values(), ...before.searches.values()]) written.add(JSON.stringify(each));
  server.requests = [];
  printed = [];
  const ids = { search: search.id, version: version.versionKey, hereFile: hereFile.id, awaitedFile: awaited.id, freshFile: freshFile.id };
  return { ...vault, old, ids, before, written, inEditor: async () => { await queue(() => session.refresh()); return held.content; } };
}

export async function leaveHostileVault(): Promise<void> {
  stopTyping();
  isLocked.set(true);
  await closeVault();
}

export async function bodyOf({ keys }: JoinedVault, item: WireItem): Promise<Body> {
  const opened = await openSealed({ ...item, data: new Uint8Array(base64ToArrayBuffer(item.data)) } as SealedItem as Parameters<typeof openSealed>[0], keys);
  if (!opened.ok) throw new Error(`${item.kind} ${item.id} doesn't open: ${opened.refusal.reason}`);
  return opened.body;
}

// ---------------------------------------------------------------- What is here

const noteLook = (id: string, content: string, tags: string[], files: string[], flags: Partial<Record<'deleted' | 'pinned' | 'archived' | 'locked', boolean>>, color?: string) =>
  ({ id, content, tags, files, deleted: !!flags.deleted, pinned: !!flags.pinned, archived: !!flags.archived, locked: !!flags.locked, color: color ?? null });
type NoteLook = ReturnType<typeof noteLook>;
const versionLook = (noteId: string, content: string, tags: string[], files: string[]) => ({ noteId, content, tags, files });
const searchLook = (id: string, name: string, query: string, deleted: boolean) => ({ searchId: id, name, query, deleted });

export interface Look {
  notes: Map<string, NoteLook>;
  versions: Map<string, ReturnType<typeof versionLook>>;
  searches: Map<string, ReturnType<typeof searchLook>>;
  /** What each stored file holds */
  files: Map<string, string>;
  /** Notes and searches deleted for good, sent or not */
  deletions: Set<string>;
}

/** Everything in the vault that a person would miss, opened */
export async function look(): Promise<Look> {
  const db = getDB();
  const filesOf = (attachments: Attachment[] = []) => Promise.all(attachments.map(async ({ filename }) => open(filename)));
  const seen: Look = { notes: new Map(), versions: new Map(), searches: new Map(), files: new Map(), deletions: new Set() };
  for (const note of await db.getAll(STORES.NOTES)) {
    seen.notes.set(note.id, noteLook(note.id, await open(note.content), await openTags(note.tags), await filesOf(note.attachments), note, note.color));
  }
  for (const version of await db.getAll(STORES.NOTE_VERSIONS)) {
    seen.versions.set(version.versionKey, versionLook(version.noteId, await open(version.content), await openTags(version.tags), await filesOf(version.attachments)));
  }
  for (const { id, name, query, deleted } of await db.getAll(STORES.SAVED_SEARCHES)) {
    seen.searches.set(id, searchLook(id, await open(name), await open(query), !!deleted));
  }
  for (const id of await db.getAllKeys(STORES.ATTACHMENTS)) {
    const bytes = await cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(await db.get(STORES.ATTACHMENTS, id))), requireMasterKey());
    seen.files.set(String(id), new TextDecoder().decode(bytes));
  }
  for (const { id } of await db.getAll(STORES.DELETIONS) as DeletionRecord[]) seen.deletions.add(id);
  return seen;
}

/** What both sides have in the end, the same in every run */
export async function endOf(vault: HostileVault): Promise<{ server: { kind: string; id?: string; noteId?: string }[] }> {
  const all = JSON.parse(JSON.stringify(await everything(vault)).replaceAll(vault.ids.search, ID(202)));
  // Of a held note they count as unsent until they come again, which nobody can tell. What the server has is compared by itself
  for (const version of all.versions) delete version.isSent;
  for (const list of Object.values(all)) if (Array.isArray(list)) list.sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
  return all;
}

/** What a body says, in the same form */
function contentsOf(body: Body): string {
  const names = 'attachments' in body ? body.attachments.map(({ filename }) => filename) : [];
  switch (body.type) {
    case 'note': return JSON.stringify(noteLook(body.id, body.content, body.tags, names, body, body.color));
    case 'version': return JSON.stringify(versionLook(body.noteId, body.content, body.tags, names));
    case 'search': return JSON.stringify(searchLook(body.id, body.name, body.query, body.deleted));
    case 'deletion': return 'deletion';
  }
}

// ---------------------------------------------------------------- What has to be true

/** Genuine changes by another device wait for these on the server, so they may come */
const CHANGED_THERE = new Set<string>([at('changedThere')]);

/** Every text, tag, name, flag, version and file is still where it was. `replaced` may be in the history instead */
export async function expectNothingLost({ before, inEditor }: HostileVault, replaced: Name[] = []): Promise<void> {
  const typed = await inEditor();
  const now = await look();
  const history = [...now.versions.values()].map(version => JSON.stringify(version));
  for (const [id, note] of before.notes) {
    const name = NAMES.find(each => at(each) === id);
    const current = now.notes.get(id);
    expect(current, `${name} is there`).toBeDefined();
    // What was typed stays in the editor, and is in its note as well
    if (id === at('typing')) {
      expect(typed).toBe(marked('typed and not saved'));
      expect(current).toEqual({ ...note, content: typed });
      continue;
    }
    if (CHANGED_THERE.has(id) || JSON.stringify(current) === JSON.stringify(note)) continue;
    expect(replaced, `${name} is as it was`).toContain(name);
    expect(history, `${name} as it was is in its history`).toContain(JSON.stringify(versionLook(id, note.content, note.tags, note.files)));
  }
  const kept = <T>(all: Map<string, T>, then: Map<string, T>, what: string) => {
    for (const [id, value] of then) expect(all.get(id), `${what} ${id}`).toEqual(value);
  };
  kept(now.versions, before.versions, 'version');
  kept(now.searches, before.searches, 'search');
  kept(now.files, before.files, 'file');
  expect([...now.deletions]).toEqual(expect.arrayContaining([...before.deletions]));
}

/** All that went up opens, under its own name, to what somebody wrote, and only the note that was deleted here is deleted there */
export async function expectOnlyWrittenSent(vault: HostileVault, requests: FakeRequest[]): Promise<void> {
  const readable = new Set((await look()).files.values());
  for (const { method, path, query, body } of requests) {
    expect(`${path} ${query} ${body instanceof Uint8Array ? new TextDecoder().decode(body) : JSON.stringify(body)}`).not.toContain(MARK);
    if (path === '/api/v2/sync/push') {
      for (const item of (body as { items: WireItem[] }).items) {
        const sent = await bodyOf(vault, item);
        if (sent.type === 'deletion') expect(item.id).toBe(at('deleted'));
        else expect(vault.written.has(contentsOf(sent)), `somebody wrote ${item.kind} ${contentsOf(sent)}`).toBe(true);
      }
    } else if (method === 'PUT') {
      const id = decodeURIComponent(path.split('/').at(-1)!);
      const stored = await fileFrom(id, body as Uint8Array, vault.keys);
      const bytes = await cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(stored)), requireMasterKey());
      expect(readable).toContain(new TextDecoder().decode(bytes));
    }
  }
}

/** No text, tag, name or key is in what a sync says, prints or stores */
export async function expectNoSecretOut({ account }: JoinedVault, outcome: SealedOutcome): Promise<void> {
  const seen = new Set<unknown>();
  const spell = (value: unknown): string => {
    if (typeof value !== 'object' || value === null) return String(value);
    if (seen.has(value)) return '';
    seen.add(value);
    if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) return new TextDecoder().decode(value as ArrayBuffer);
    if (value instanceof Map || value instanceof Set) return [...value].map(spell).join(' ');
    return Reflect.ownKeys(value).map(key => `${String(key)} ${spell(Reflect.get(value, key))}`).join(' ');
  };
  const secrets = [MARK, account.apiKey, btoa(String.fromCharCode(...SYNC_KEY))];
  const db = getDB();
  const stored: unknown[] = [];
  for (const name of db.objectStoreNames) stored.push(await db.getAll(name), await db.getAllKeys(name));
  for (const [where, value] of Object.entries({ outcome, printed, stored })) {
    const text = spell(value);
    for (const secret of secrets) expect(text.includes(secret), `${secret} in what is ${where}`).toBe(false);
  }
}

export async function expectLockFree(): Promise<void> {
  expect(await alone(async () => 'free')).toBe('free');
  expect(get(isLocked)).toBe(false);
}
