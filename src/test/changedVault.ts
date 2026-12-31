/**
 * A vault holding one of each thing that can be changed, and every way this client changes
 * a note or a saved search. Dates, ids and nonces are fixed, so that two runs store the
 * same bytes. For recordChange.test.ts.
 */
import { vi } from 'vitest';
import {
  addTagsToNotes, archiveNotes, combineNotes, deleteNotes, removeTagsFromNotes, setColorForNotes,
} from '../lib/services/bulkOperationsService';
import {
  raiseConflictWithStoredNote, resolveKeepBoth, resolveKeepBothDrawings, resolveKeepMine, resolveKeepServer, resolveMerge,
  storeConflict,
} from '../lib/services/conflictService';
import { cryptoService, encryptExtra, encryptStringArray } from '../lib/services/crypto';
import { getDB, initDB, STORES } from '../lib/services/db';
import { importNotes, type ImportStrategy } from '../lib/services/exportService';
import { inboxService } from '../lib/services/inboxService';
import { keyManager } from '../lib/services/keyManager';
import { noteRepository } from '../lib/services/noteRepository';
import { noteService } from '../lib/services/noteService';
import { savedSearchRepository } from '../lib/services/savedSearchRepository';
import { syncRepository } from '../lib/services/syncRepository';
import { notes } from '../lib/stores/appStore';
import { pageLine } from '../lib/utils/drawingNote';
import type { Attachment, ConflictData, Note, NoteVersion, SavedSearch } from '../lib/types';
import { LOCAL_KEY, SERVER } from './secrets';

export const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const MADE = '2026-10-01T10:00:00.000Z';
export const BEFORE = '2026-11-01T10:00:00.000Z';
export const NOW = '2026-12-01T10:00:00.000Z';

export const MAIN = ID(1);
export const OTHER = ID(2);
export const BINNED = ID(3);
export const HELD = ID(4);
export const FRESH = ID(5);
export const ARCHIVED = ID(6);
export const LOCKED = ID(7);
export const SEARCH = ID(20);
export const SEARCH_2 = ID(21);
const FILE = ID(40);
const SERVER_FILE = ID(41);

/** How the note that is changed stands with the server */
export type Start = 'clean' | 'unsent' | 'never sent' | 'without a hash' | 'in conflict';

let key: CryptoKey;

/** Make ids, nonces and the time the same in every run */
export function fixRandomness(): void {
  let ids = 0;
  let nonces = 0;
  vi.useFakeTimers({ toFake: ['Date'], now: new Date(BEFORE) });
  vi.spyOn(crypto, 'randomUUID').mockImplementation(() =>
    `b0000000-0000-4000-8000-${String(++ids).padStart(12, '0')}`);
  vi.spyOn(cryptoService, 'generateIV').mockImplementation(() => {
    const nonce = new Uint8Array(12);
    new DataView(nonce.buffer).setUint32(8, ++nonces);
    return nonce;
  });
}

const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, key));
const encryptTags = async (tags: string[]) => [JSON.stringify(await encryptStringArray(tags, key))];

async function file(id: string, extra?: string): Promise<Attachment> {
  await getDB().put(STORES.ATTACHMENTS, new TextEncoder().encode(await encrypt(id)).buffer, id);
  return { id, filename: await encrypt(`${id}.ink.png`), mimeType: 'image/png', size: 3, data: id, ...(extra && { extra }) };
}

/** What only a device that has joined can hold */
export interface Sealed {
  extra: string;
  fileExtra: string;
  serverExtra: string;
}

export async function sealedFields(): Promise<Sealed> {
  return {
    extra: (await encryptExtra({ mood: 'good' }, key))!,
    fileExtra: (await encryptExtra({ alt: 'a photo' }, key))!,
    serverExtra: (await encryptExtra({ mood: 'theirs' }, key))!,
  };
}

export async function openVault(): Promise<void> {
  key = await crypto.subtle.importKey('raw', LOCAL_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: LOCAL_KEY.slice(), derivedAt: Date.now() });
  await initDB();
}

export async function fillVault(start: Start, { drawing = false, sealed }: { drawing?: boolean; sealed?: Sealed } = {}): Promise<void> {
  const db = getDB();
  const attachment = await file(FILE, sealed?.fileExtra);
  const base: Omit<Note, 'id' | 'content' | 'tags'> = {
    createdAt: MADE, modifiedAt: BEFORE, syncedAt: BEFORE, attachments: [], pinned: false, archived: false, locked: false,
    deleted: false, version: 1, wordWrap: true, syntaxLanguage: 'markdown', showPreview: false, color: 'blue', needsSync: false,
    ...(sealed && { extra: sealed.extra }),
  };
  const hashed = async (note: Note, name: string): Promise<Note> => {
    const contentHash = await cryptoService.computeContentHash(note);
    return { ...note, contentHash, parentHash: `${name} parent`, hashChain: [contentHash, `${name} parent`, `${name} old`], serverHash: `${name} old` };
  };

  let main = await hashed({
    ...base, id: MAIN, content: await encrypt(drawing ? pageLine('One', FILE) : `text ![p](attachment:${FILE})`),
    tags: await encryptTags(['Work', 'home']), attachments: [attachment], ...(drawing && { syntaxLanguage: 'drawing' }),
  }, 'main');
  if (start === 'unsent') main = { ...main, needsSync: true, serverHash: 'main parent' };
  if (start === 'never sent') main = { ...main, needsSync: true, syncedAt: undefined, serverHash: undefined };
  if (start === 'without a hash') {
    main = { ...main, contentHash: undefined, parentHash: undefined, hashChain: undefined, serverHash: undefined };
  }
  const bin = { deleted: true, deletedAt: BEFORE };
  const stored: Note[] = [
    main,
    await hashed({ ...base, id: OTHER, createdAt: BEFORE, content: await encrypt('other text'), tags: await encryptTags(['work', 'dog']) }, 'other'),
    await hashed({ ...base, ...bin, id: BINNED, content: await encrypt('binned'), tags: [], binnedAt: MADE }, 'binned'),
    await hashed({ ...base, ...bin, id: HELD, content: await encrypt('held'), tags: [], deletionHeld: true }, 'held'),
    // As it was made, so its first edit keeps it in history
    await hashed({ ...base, id: FRESH, version: 0, content: await encrypt('fresh'), tags: [] }, 'fresh'),
  ];
  const { content } = stored[1];
  stored.push(
    await hashed({ ...base, id: ARCHIVED, content, tags: [], archived: true, archivedAt: BEFORE }, 'archived'),
    await hashed({ ...base, id: LOCKED, content, tags: [], locked: true, lockedAt: BEFORE }, 'locked'),
  );
  for (const note of stored) await db.put(STORES.NOTES, note);
  await db.put(STORES.THUMBNAILS, new Uint8Array([1, 2, 3]).buffer, FILE);

  const old: NoteVersion = {
    versionKey: `${MAIN}:0`, noteId: MAIN, version: 0, createdAt: MADE, syncedAt: MADE, content: await encrypt('first text'),
    tags: await encryptTags(['first']), attachments: [attachment], syntaxLanguage: 'python', wordWrap: false, color: 'red',
    reason: 'manual-sync', contentHash: 'main old', parentHash: null, ...(sealed && { extra: sealed.serverExtra }),
  };
  await db.put(STORES.NOTE_VERSIONS, old);

  const search = async (id: string, order: number): Promise<SavedSearch> => ({
    id, name: await encrypt(`search ${order}`), query: await encrypt('#work'), order, createdAt: MADE, modifiedAt: BEFORE,
    syncedAt: BEFORE, deleted: false, version: 3, needsSync: start !== 'clean', ...(sealed && { extra: sealed.extra }),
  });
  await db.put(STORES.SAVED_SEARCHES, await search(SEARCH, 1));
  await db.put(STORES.SAVED_SEARCHES, await search(SEARCH_2, 2));

  await syncRepository.updateNoteSyncMetadata(MAIN, { lastSyncStatus: 'synced', uploadedAttachmentIds: [FILE] });
  if (start === 'in conflict') await storeConflict(MAIN, await serverSide(drawing, sealed));
  await syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: SERVER, userId: ID(900), clientId: ID(901), apiKey: await encrypt('key'),
  });

  notes.set(await noteService.getNotesForList());
}

async function serverSide(drawing: boolean, sealed?: Sealed): Promise<Omit<ConflictData, 'noteId' | 'detectedAt'>> {
  const serverFile = await file(SERVER_FILE, sealed?.fileExtra);
  const text = drawing ? [pageLine('One', FILE), pageLine('Two', SERVER_FILE)].join('\n') : `theirs ![p](attachment:${SERVER_FILE})`;
  return {
    serverContent: await encrypt(text), serverTags: [await encrypt('"Theirs"')], serverModifiedAt: BEFORE, serverVersion: 4,
    serverAttachments: [serverFile], serverPinned: true, serverSyntaxLanguage: drawing ? 'drawing' : 'plain', serverWordWrap: false,
    serverContentHash: 'server', serverParentHash: 'main old', serverHashChain: ['server', 'main old'], ancestorHash: 'main old',
    ...(sealed && {
      serverCreatedAt: MADE, serverArchived: true, serverArchivedAt: BEFORE, serverLocked: true, serverLockedAt: BEFORE,
      serverDeleted: false, serverColor: 'green', serverExtra: sealed.serverExtra,
    }),
  };
}

const importing = (strategy: ImportStrategy, note: Record<string, unknown>) => async () => {
  const result = await importNotes({
    version: '1.0', exportDate: NOW,
    notes: [{ createdAt: MADE, modifiedAt: '2026-11-15T10:00:00.000Z', content: 'imported', tags: ['in'], attachments: [], pinned: true, ...note }],
  } as never, strategy);
  if (result.errors.length > 0) throw new Error(result.errors.join());
};

/** What a joined device records for a change */
export interface Recorded {
  /** The note whose record is changed, if it isn't MAIN */
  note?: string;
  /** A new token on its chain, a token on the server's, the server's own, nothing, or only what this device keeps for itself */
  record: 'extended' | 'on the server\'s' | 'the server\'s' | 'nothing' | 'only here' | 'gone';
  /** How many notes it makes */
  makes?: number;
  /** The kept versions it makes */
  versions?: number;
  binned?: string[];
}

export interface Change {
  name: string;
  run: () => Promise<unknown>;
  joined: Recorded;
  /** For a change that is only possible there */
  start?: 'in conflict';
  drawing?: boolean;
}

const edit = (updates: Parameters<typeof noteService.updateNote>[1], id = MAIN) => () => noteService.updateNote(id, updates);
const extended: Recorded = { record: 'extended' };
const nothing: Recorded = { record: 'nothing' };

export const NOTE_CHANGES: Change[] = [
  { name: 'create', run: () => noteService.createNote('new', ['a']), joined: { record: 'nothing', makes: 1 } },
  {
    name: 'create with everything', joined: { record: 'nothing', makes: 1 },
    run: () => noteService.createNote('new', [], { pinned: true, locked: true, archived: true, wordWrap: false, syntaxLanguage: 'css', showPreview: true, color: 'red', modifiedAt: BEFORE }),
  },
  { name: 'edit the text', run: edit({ content: 'typed' }), joined: extended },
  { name: 'edit the text for the first time', run: edit({ content: 'typed' }, FRESH), joined: { ...extended, note: FRESH, versions: 1 } },
  { name: 'save what is stored', run: edit({ content: `text ![p](attachment:${FILE})`, tags: ['Work', 'home'], pinned: false, showPreview: false }), joined: nothing },
  { name: 'tags', run: edit({ tags: ['Work'] }), joined: extended },
  { name: 'language', run: edit({ syntaxLanguage: 'python' }), joined: extended },
  { name: 'word wrap', run: edit({ wordWrap: false }), joined: extended },
  { name: 'colour', run: edit({ color: 'red' }), joined: extended },
  { name: 'no colour', run: edit({ color: undefined }), joined: extended },
  { name: 'preview', run: edit({ showPreview: true }), joined: { record: 'only here' } },
  { name: 'preview of a new note', run: edit({ showPreview: true }, FRESH), joined: { record: 'only here', note: FRESH } },
  { name: 'preview and text', run: edit({ showPreview: true, content: 'typed' }), joined: extended },
  { name: 'attach a file', run: async () => noteService.updateNote(MAIN, { attachments: [(await noteRepository.getById(MAIN))!.attachments[0], await file(ID(42))] }), joined: extended },
  { name: 'remove a file', run: edit({ attachments: [] }), joined: extended },
  { name: 'replace a file', run: () => noteService.replaceAttachment(MAIN, FILE, new File(['new'], 'new.txt', { type: 'text/plain' })), joined: { ...extended, versions: 1 } },
  { name: 'pin', run: () => noteService.togglePin(MAIN), joined: extended },
  { name: 'pin in a save', run: edit({ pinned: true }), joined: extended },
  { name: 'archive', run: () => noteService.archiveNote(MAIN), joined: extended },
  { name: 'unarchive', run: () => noteService.unarchiveNote(MAIN), joined: nothing },
  { name: 'lock', run: () => noteService.lockNote(MAIN), joined: extended },
  { name: 'unlock', run: () => noteService.unlockNote(MAIN), joined: nothing },
  { name: 'unarchive an archived note', run: () => noteService.unarchiveNote(ARCHIVED), joined: { ...extended, note: ARCHIVED } },
  { name: 'unlock a locked note', run: () => noteService.unlockNote(LOCKED), joined: { ...extended, note: LOCKED } },
  { name: 'touch', run: () => noteRepository.touch(MAIN), joined: nothing },
  { name: 'put in the bin', run: () => noteService.deleteNote(MAIN), joined: { ...extended, binned: [MAIN] } },
  { name: 'put in the bin again', run: () => noteService.deleteNote(BINNED), joined: { ...nothing, note: BINNED } },
  { name: 'take out of the bin', run: () => noteService.restoreNote(BINNED), joined: { ...extended, note: BINNED } },
  { name: 'take out a held note', run: () => noteService.restoreNote(HELD), joined: { ...extended, note: HELD } },
  { name: 'take out what is not in it', run: () => noteService.restoreNote(MAIN), joined: nothing },
  { name: 'delete for good', run: () => noteService.permanentlyDeleteNote(MAIN), joined: { record: 'gone' } },
  { name: 'delete a held note for good', run: () => noteService.permanentlyDeleteNote(HELD), joined: { record: 'gone', note: HELD } },
  { name: 'purge', run: () => noteService.purgeOldDeletedNotes(), joined: { record: 'gone', note: BINNED } },
  { name: 'combine', run: () => combineNotes([MAIN, OTHER]), joined: { ...extended, makes: 1, binned: [MAIN, OTHER] } },
  { name: 'duplicate', run: () => noteService.duplicateNote(MAIN), joined: { ...nothing, makes: 1 } },
  { name: 'add tags to several', run: () => addTagsToNotes([MAIN, OTHER], ['dog']), joined: extended },
  { name: 'remove tags from several', run: () => removeTagsFromNotes([MAIN, OTHER], ['dog']), joined: { ...extended, note: OTHER } },
  { name: 'colour several', run: () => setColorForNotes([MAIN], 'red'), joined: extended },
  { name: 'archive several', run: () => archiveNotes([MAIN]), joined: extended },
  { name: 'put several in the bin', run: () => deleteNotes([MAIN]), joined: { ...extended, binned: [MAIN] } },
  { name: 'import a new note', run: importing('skip', { id: ID(50) }), joined: { ...nothing, makes: 1 } },
  { name: 'import as another', run: importing('merge', { id: MAIN }), joined: { ...nothing, makes: 1 } },
  { name: 'import what is here', run: importing('skip', { id: MAIN }), joined: nothing },
  { name: 'import and replace', run: importing('replace', { id: MAIN }), joined: { ...extended, versions: 2 } },
  {
    name: 'import and replace, with files', joined: { ...extended, versions: 2 },
    run: importing('replace', { id: MAIN, archived: true, locked: true, attachments: [{ id: FILE, filename: 'a.txt', mimeType: 'text/plain', data: 'AAAA' }] }),
  },
  { name: 'import over a note in the bin', run: importing('replace', { id: BINNED }), joined: { ...extended, note: BINNED, versions: 2 } },
  { name: 'close the editor', run: () => noteService.keepClosingVersion(MAIN), joined: { record: 'only here', versions: 1 } },
  { name: 'restore a version', run: () => noteService.restoreNoteVersion(MAIN, `${MAIN}:0`), joined: { ...extended, versions: 1 } },
  {
    name: 'accept from the inbox', joined: { ...nothing, makes: 1 },
    run: () => inboxService.acceptItem({ id: ID(60), content: 'mail', tags: ['mail'], createdAt: MADE, sizeBytes: 4 }),
  },
  { name: 'find a pulled copy in the way', run: () => raiseConflictWithStoredNote(MAIN), joined: nothing },
  { name: 'keep mine', run: () => resolveKeepMine(MAIN), joined: { record: 'on the server\'s', versions: 1 }, start: 'in conflict' },
  { name: 'keep the server\'s', run: () => resolveKeepServer(MAIN), joined: { record: 'the server\'s', versions: 1 }, start: 'in conflict' },
  { name: 'keep both', run: () => resolveKeepBoth(MAIN), joined: { record: 'on the server\'s', makes: 1 }, start: 'in conflict' },
  { name: 'keep both drawings', run: () => resolveKeepBothDrawings(MAIN), joined: { record: 'on the server\'s', versions: 1 }, start: 'in conflict', drawing: true },
  { name: 'merge', run: () => resolveMerge(MAIN, 'merged', ['both']), joined: { record: 'on the server\'s', versions: 2 }, start: 'in conflict' },
];

export interface SearchChange {
  name: string;
  run: () => Promise<unknown>;
  /** The searches that get a new token */
  changed: string[];
  makes?: number;
}

export const SEARCH_CHANGES: SearchChange[] = [
  { name: 'create a search', run: () => savedSearchRepository.create('mine', 'cat'), changed: [], makes: 1 },
  { name: 'edit a search', run: () => savedSearchRepository.update(SEARCH, { name: 'mine', query: 'cat' }), changed: [SEARCH] },
  { name: 'save a search as it is', run: () => savedSearchRepository.update(SEARCH, { name: 'search 1', query: '#work' }), changed: [] },
  { name: 'reorder searches', run: () => savedSearchRepository.reorder([SEARCH_2, SEARCH]), changed: [SEARCH, SEARCH_2] },
  { name: 'reorder them as they are', run: () => savedSearchRepository.reorder([SEARCH, SEARCH_2]), changed: [] },
  { name: 'delete a search', run: () => savedSearchRepository.softDelete(SEARCH), changed: [SEARCH] },
  { name: 'delete a search for good', run: () => savedSearchRepository.permanentDelete(SEARCH), changed: [] },
  { name: 'look for unencrypted searches', run: () => savedSearchRepository.encryptLegacyRows(), changed: [] },
];

// ---------------------------------------------------------------- What is stored

type Rows = Map<string, Record<string, unknown>>;
const SHOWN = [STORES.NOTES, STORES.NOTE_VERSIONS, STORES.DELETIONS, STORES.SAVED_SEARCHES, STORES.SYNC_METADATA] as const;

export async function readRows(): Promise<Rows> {
  const rows: Rows = new Map();
  for (const store of SHOWN) {
    const [keys, values] = [await getDB().getAllKeys(store), await getDB().getAll(store)];
    keys.forEach((id, index) => rows.set(`${store} ${id}`, values[index] as unknown as Record<string, unknown>));
  }
  for (const store of [STORES.ATTACHMENTS, STORES.THUMBNAILS] as const) {
    for (const id of await getDB().getAllKeys(store)) {
      const bytes = new Uint8Array((await getDB().get(store, id))!);
      rows.set(`${store} ${id}`, { bytes: btoa(String.fromCharCode(...bytes)) });
    }
  }
  return rows;
}

/** Text in place of its encrypted form. The hashes are of that form, so they still tell it apart */
async function readable(value: unknown): Promise<unknown> {
  if (typeof value === 'string' && value.startsWith('{"ciphertext"')) {
    return `encrypted: ${await cryptoService.decryptText(JSON.parse(value), key)}`;
  }
  if (Array.isArray(value)) return Promise.all(value.map(readable));
  if (typeof value !== 'object' || value === null) return value;
  return Object.fromEntries(await Promise.all(Object.entries(value).map(async ([name, held]) => [name, await readable(held)])));
}

/** Every field that differs between two readings of the vault, with what it became */
export async function differences(before: Rows, after: Rows): Promise<Record<string, unknown>> {
  const found: Record<string, unknown> = {};
  for (const id of [...new Set([...before.keys(), ...after.keys()])].sort()) {
    const [was, is] = [before.get(id), after.get(id)];
    if (!is) {
      found[id] = 'removed';
      continue;
    }
    const fields = [...new Set([...Object.keys(was ?? {}), ...Object.keys(is)])].sort();
    const changed = fields.filter(field => JSON.stringify(was?.[field]) !== JSON.stringify(is[field]));
    if (changed.length > 0) {
      found[was ? id : `${id} (new)`] = Object.fromEntries(
        await Promise.all(changed.map(async field => [field, await readable(is[field]) ?? '(none)']))
      );
    }
  }
  return found;
}
