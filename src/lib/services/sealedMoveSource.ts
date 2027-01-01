/**
 * What a move reads: the account as its server has it now, each item and file of it sealed under the
 * new key. One way for an account from before sealed sync, whose items the shared rules convert
 * (sealedConvert.ts), and one for a sealed one that gets another key, whose bodies stay as they are.
 *
 * Nothing is stored here, and nothing is taken from this device's own copy of anything.
 */

import { arrayBufferToBase64 } from '../utils/base64';
import { rewriteAttachmentReferences } from '../utils/attachmentMarkdown';
import { getNoteTitle } from '../utils/noteTitle';
import type { MoveTrouble, SealedItem, SealedKind } from '../types';
import { cryptoService, decryptJSON } from './crypto';
import { isToken, isUuid, type Body, type NoteBody, type VersionBody } from './sealedBody';
import {
  getBlob, getItem, getOldBlob, pullItems, pullOldPage, SealedSyncError, type SealedServer, type VaultRef,
} from './sealedClient';
import {
  convertDeletion, convertNote, convertSearch, convertVersion, type Converted, type OpenedAttachment, type OpenedDeletion, type OpenedNote, type OpenedSearch, type OpenedVersion,
} from './sealedConvert';
import { openBlob, SealedDataError, sealBlob, type SyncKeys } from './sealedFormat';
import { itemsAtMost } from './sealedPull';
import { isKnownKind, openSealed, sealBody, sealDeletionBody, UnwritableItem } from './sealedItems';

/** Why something can't be moved as it is. `field` says what of it is to blame */
export interface Trouble {
  reason: MoveTrouble;
  field?: string;
}

/** For the person to know it by, where it can be read. The title of a file is its name */
export interface About {
  title?: string;
  date?: string;
}

/** A file that is there and can't be moved. `entry` as in `SourceItem`, where it could be had */
export class UnmovableFile extends Error {
  constructor(readonly trouble: Trouble, readonly entry?: string) {
    super('A file can\'t be moved');
  }
}

/** The account has something that only a later version of the app knows */
export class UnknownKind extends Error {
  constructor() {
    super('The account holds a kind of item that isn\'t known');
  }
}

export interface SourceItem {
  kind: SealedKind;
  id: string;
  /** For a version */
  noteId?: string;
  isGone: boolean;
  /** Every file that it names */
  files: string[];
  seal(): Promise<{ ok: true; item: SealedItem } | { ok: false; trouble: Trouble; canCopy?: true }>;
  about(): Promise<About>;
  /** A hash of it as the server sent it, which says whether it is still what the person was shown */
  entry(): Promise<string>;
  /** What it calls one of its files, where that can be read */
  nameOfFile(id: string): Promise<string | undefined>;
  /**
   * As a note, or a version of one, under ids that a sealed account can have. Null if that can't be either
   * @param to - The id of the copied note. Without it a note gets one that follows from its id and what is
   * in it: the same on every device that has the old key, and however often it is asked for
   */
  copy?(to?: string): Promise<ItemCopy | null>;
}

export interface ItemCopy {
  body: NoteBody | VersionBody;
  /** Where its files are, and what they are called in the copy */
  files: { from: string; to: string }[];
  /** For a version whose key names its number: one that says nothing of that */
  otherKey?: string;
  /** Of a version: it had no hash, so the one in `body` was made under the key of this move */
  lacksHash?: true;
}

export interface SourcePage {
  items: SourceItem[];
  nextCursor: string;
  hasMore: boolean;
  /** How many of what the server counts are on this page: items, or only notes of an old account */
  counted: number;
  /** And how many come after it, where it says so */
  remaining?: number;
}

export interface SourceFile {
  sealed: Uint8Array;
  /** As that of an item */
  entry(): Promise<string>;
}

export interface MoveSource {
  /** What `counted` and `remaining` say of its pages is said of the notes alone */
  countsNotesOnly?: true;
  page(cursor: string): Promise<SourcePage>;
  /** Under the new key. Null if the server has none. Throws an UnmovableFile for one that can't be had */
  file(id: string): Promise<SourceFile | null>;
  /** One by its name, where the server can be asked for that. Null if it has none */
  item?(kind: string, id: string): Promise<SourceItem | null>;
  /** A file as the person added it, for a copy of its note */
  openFile?(id: string): Promise<Uint8Array | null>;
}

/** Runs a request, again if it fails for something that passes */
export type Patiently = <Result>(request: () => Promise<Result>) => Promise<Result>;

const entryHash = async (what: string | Uint8Array): Promise<string> =>
  arrayBufferToBase64(await crypto.subtle.digest('SHA-256', (typeof what === 'string' ? new TextEncoder().encode(what) : what) as BufferSource));

const ID_FIELDS = ['id', 'noteId', 'versionKey', 'attachments'];
const DATE_FIELDS = ['createdAt', 'modifiedAt', 'syncedAt', 'deletedAt', 'archivedAt', 'lockedAt'];

const troubleWith = (field: string): Trouble => ({
  reason: ID_FIELDS.includes(field) ? 'badId' : DATE_FIELDS.includes(field) ? 'badDate' : 'unreadable', field,
});

/** Seal a body under the new key, or say what of it no client could read */
async function sealedAs(name: { kind: SealedKind; id: string }, body: Body, keys: SyncKeys): ReturnType<SourceItem['seal']> {
  try {
    const item = body.type === 'deletion'
      ? await sealDeletionBody({ kind: name.kind === 'search' ? 'search' : 'note', id: name.id }, body, keys)
      : await sealBody(body, keys);
    return { ok: true, item };
  } catch (error) {
    if (error instanceof UnwritableItem) return { ok: false, trouble: troubleWith(error.field) };
    throw error;
  }
}

/** What a file is refused with that is there, but larger than this client reads or under an id that can't be asked for */
function fileTrouble(error: unknown): never {
  if (error instanceof SealedSyncError && error.reason === 'reply_too_large') throw new UnmovableFile({ reason: 'tooLarge' });
  if (error instanceof SealedSyncError && error.reason === 'cannot_ask') throw new UnmovableFile({ reason: 'badId', field: 'id' });
  throw error;
}

const aboutBody = (body: Body): About => {
  switch (body.type) {
    case 'note': return { title: getNoteTitle(body), date: body.modifiedAt };
    case 'version': return { title: getNoteTitle(body), date: body.createdAt };
    case 'search': return { title: body.name, date: body.modifiedAt };
    case 'deletion': return { date: body.deletedAt };
  }
};

// ---------------------------------------------------------------- A sealed account

/** @param keys - Those that the account has now, and the new ones */
export function readySource(server: SealedServer, vault: VaultRef, keys: { from: SyncKeys; to: SyncKeys }, patiently: Patiently): MoveSource {
  const sourceItem = (item: SealedItem): SourceItem => {
    if (!isKnownKind(item)) throw new UnknownKind();
    const { kind, id, noteId, blobs, gone } = item;
    const open = () => openSealed(item, keys.from);
    return {
      kind, id, isGone: gone, files: blobs, ...(noteId !== null && { noteId }),
      async seal() {
        const opened = await open();
        return opened.ok ? sealedAs({ kind, id }, opened.body, keys.to) : { ok: false, trouble: { reason: 'unreadable' } };
      },
      async about() {
        const opened = await open();
        return opened.ok ? aboutBody(opened.body) : {};
      },
      entry: async () => entryHash(JSON.stringify([item.rev, await entryHash(item.data)])),
      async nameOfFile(file) {
        const opened = await open();
        return opened.ok && 'attachments' in opened.body ? opened.body.attachments.find(({ id: of }) => of === file)?.filename : undefined;
      },
    };
  };
  /** An entry of a page that is no item, but has a name */
  const unreadable = (kind: SealedKind, id: string, rev?: string, noteId?: string): SourceItem => ({
    kind, id, isGone: false, files: [], ...(noteId !== undefined && { noteId }),
    seal: async () => ({ ok: false, trouble: { reason: 'unreadable' } }),
    about: async () => ({}),
    entry: () => entryHash(JSON.stringify([rev ?? null])),
    nameOfFile: async () => undefined,
  });

  return {
    async page(cursor) {
      const { items, unreadable: entries, nextCursor, hasMore, remaining } = await patiently(() => pullItems(server, vault, cursor));
      const named = entries.map(({ kind, id, rev, noteId }) => {
        // What has no name can't be left behind either
        if (kind === undefined || id === undefined) throw new SealedSyncError('unreadable_reply');
        if (kind !== 'note' && kind !== 'version' && kind !== 'search') throw new UnknownKind();
        return unreadable(kind, id, rev, noteId);
      });
      return { items: [...items.map(sourceItem), ...named], nextCursor, hasMore, counted: items.length + named.length, remaining };
    },
    async item(kind, id) {
      const item = await patiently(() => getItem(server, vault, kind, id));
      return item && sourceItem(item);
    },
    async file(id) {
      const sealed = await patiently(() => getBlob(server, vault, id)).catch(fileTrouble);
      if (!sealed) return null;
      let bytes: Uint8Array;
      try {
        bytes = await openBlob(keys.from, id, sealed);
      } catch (error) {
        if (error instanceof SealedDataError) throw new UnmovableFile({ reason: 'unreadable' }, await entryHash(sealed));
        throw error;
      }
      return { sealed: await sealBlob(keys.to, id, bytes), entry: () => entryHash(sealed) };
    },
  };
}

// ---------------------------------------------------------------- An account from before sealed sync

type Fields = Record<string, unknown>;

class Unopened extends Error {
  constructor(readonly field: string) {
    super('An item can\'t be opened');
  }
}

/** A field of an entry, null as good as missing, if it is of its type. The shared rules go by that */
function given<Type extends 'string' | 'number' | 'boolean'>(fields: Fields, field: string, type: Type) {
  const value = fields[field] ?? undefined;
  if (value !== undefined && typeof value !== type) throw new Unopened(field);
  return value as { string: string; number: number; boolean: boolean }[Type] | undefined;
}

function givenList(fields: Fields, field: string): unknown[] {
  const value = fields[field] ?? [];
  if (!Array.isArray(value)) throw new Unopened(field);
  return value;
}

const texts = (fields: Fields, field: string): string[] => givenList(fields, field).map(entry => {
  if (typeof entry !== 'string') throw new Unopened(field);
  return entry;
});

interface Encrypted { ciphertext: string; iv: string }

function encryptedIn(text: string): Encrypted | undefined {
  try {
    const { ciphertext, iv } = JSON.parse(text) as Partial<Encrypted>;
    return typeof ciphertext === 'string' && typeof iv === 'string' ? { ciphertext, iv } : undefined;
  } catch {
    return undefined;
  }
}

/** The names that no sealed account can have, each made into one that it can: the same on every device that has the old key */
async function idFor(oldKey: Uint8Array, kind: string, id: string): Promise<string> {
  const key = await crypto.subtle.importKey('raw', oldKey as BufferSource, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  const mac = new Uint8Array(await crypto.subtle.sign('HMAC', key, new TextEncoder().encode(`jottery/copy\n${kind}\n${id}`)), 0, 16);
  mac[6] = (mac[6] & 0x0f) | 0x40; // a UUID of version 4
  mac[8] = (mac[8] & 0x3f) | 0x80;
  const hex = [...mac].map(byte => byte.toString(16).padStart(2, '0')).join('');
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
}

/** What a server of version 1 is asked with */
export interface OldAccount {
  /** The key that the account's wrapped key holds, and this vault's own if that is another: what one of them opens is readable */
  oldKeys: { key: CryptoKey; bytes: Uint8Array }[];
  /** Files that the pages needn't bring */
  knownFiles: string[];
}

export function legacySource(server: SealedServer, { oldKeys, knownFiles }: OldAccount, newKeys: SyncKeys, patiently: Patiently): MoveSource {
  async function withAnyKey<Result>(open: (key: CryptoKey) => Promise<Result>): Promise<Result> {
    let failure: unknown;
    for (const { key } of oldKeys) {
      try {
        return await open(key);
      } catch (error) {
        failure = error;
      }
    }
    throw failure;
  }

  /** Exactly the text that was encrypted. decryptText would drop a byte order mark */
  async function opened(field: string, text: string | undefined): Promise<string> {
    const encrypted = text === undefined ? undefined : encryptedIn(text);
    if (!encrypted) throw new Unopened(field);
    try {
      const bytes = await withAnyKey(key => cryptoService.decryptBinary(encrypted, key));
      return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
    } catch {
      throw new Unopened(field);
    }
  }

  const openedTags = async (fields: Fields): Promise<string[]> => {
    const lists = await Promise.all(texts(fields, 'tags').map(async entry => {
      const encrypted = encryptedIn(entry);
      if (!encrypted) throw new Unopened('tags');
      return withAnyKey(key => decryptJSON<unknown>(encrypted, key)).catch(() => { throw new Unopened('tags'); });
    }));
    return lists.flat().filter(tag => typeof tag === 'string');
  };

  /** The ids of the files, also of an item that doesn't open */
  const filesOf = (fields: Fields): string[] => (Array.isArray(fields.attachments) ? fields.attachments : [])
    .flatMap(entry => typeof (entry as Fields | null)?.id === 'string' ? [(entry as { id: string }).id] : []);

  const openedFiles = (fields: Fields): Promise<OpenedAttachment[]> => Promise.all(givenList(fields, 'attachments').map(async entry => {
    const file = (entry ?? {}) as Fields;
    const id = given(file, 'id', 'string');
    const filename = given(file, 'filename', 'string');
    if (id === undefined || filename === undefined) throw new Unopened('attachments');
    return {
      // Old clients sent a name as it was
      id, filename: encryptedIn(filename) ? await opened('attachments', filename) : filename,
      mimeType: given(file, 'mimeType', 'string') ?? '', size: given(file, 'size', 'number') ?? 0,
    };
  }));

  /** What a note and a version both have */
  const openedContents = async (fields: Fields) => ({
    version: given(fields, 'version', 'number') ?? 0,
    createdAt: given(fields, 'createdAt', 'string') ?? '',
    content: await opened('content', given(fields, 'content', 'string')),
    tags: await openedTags(fields),
    attachments: await openedFiles(fields),
    syntaxLanguage: given(fields, 'syntaxLanguage', 'string'),
    wordWrap: given(fields, 'wordWrap', 'boolean'),
    color: given(fields, 'color', 'string'),
    contentHash: given(fields, 'contentHash', 'string'),
    parentHash: given(fields, 'parentHash', 'string'),
  });

  const openedNote = async (fields: Fields): Promise<OpenedNote> => ({
    ...await openedContents(fields),
    id: fields.id as string,
    modifiedAt: given(fields, 'modifiedAt', 'string') ?? '',
    pinned: given(fields, 'pinned', 'boolean'),
    archived: given(fields, 'archived', 'boolean'),
    archivedAt: given(fields, 'archivedAt', 'string'),
    locked: given(fields, 'locked', 'boolean'),
    lockedAt: given(fields, 'lockedAt', 'string'),
    deleted: given(fields, 'deleted', 'boolean'),
    deletedAt: given(fields, 'deletedAt', 'string'),
    hashChain: fields.hashChain === null || fields.hashChain === undefined ? undefined : texts(fields, 'hashChain'),
  });

  const openedVersion = async (fields: Fields): Promise<OpenedVersion> => ({
    ...await openedContents(fields),
    versionKey: fields.versionKey as string,
    noteId: fields.noteId as string,
    syncedAt: given(fields, 'syncedAt', 'string'),
    reason: given(fields, 'reason', 'string'),
  });

  const openedSearch = async (fields: Fields): Promise<OpenedSearch> => ({
    id: fields.id as string,
    name: await opened('name', given(fields, 'name', 'string')),
    query: await opened('query', given(fields, 'query', 'string')),
    order: given(fields, 'order', 'number'),
    createdAt: given(fields, 'createdAt', 'string') ?? '',
    modifiedAt: given(fields, 'modifiedAt', 'string') ?? '',
    deleted: given(fields, 'deleted', 'boolean'),
    deletedAt: given(fields, 'deletedAt', 'string'),
    version: given(fields, 'version', 'number') ?? 0,
  });

  const openedDeletion = async (fields: Fields): Promise<OpenedDeletion> => ({ id: fields.id as string, deletedAt: given(fields, 'deletedAt', 'string') ?? '' });

  /** An entry's own id, without which it can't be named to anybody */
  function idIn(entry: unknown, field: string): string {
    const id = typeof entry === 'object' && entry !== null ? (entry as Fields)[field] : undefined;
    if (typeof id !== 'string') throw new SealedSyncError('unreadable_reply');
    return id;
  }

  async function sealedFrom<Opened, Of extends Body>(
    name: { kind: SealedKind; id: string }, open: () => Promise<Opened>, convert: (opened: Opened, keys: SyncKeys) => Promise<Converted<Of>>
  ): ReturnType<SourceItem['seal']> {
    let converted: Converted<Of>;
    try {
      converted = await convert(await open(), newKeys);
    } catch (error) {
      if (error instanceof Unopened) return { ok: false, trouble: { reason: 'unreadable', field: error.field } };
      throw error;
    }
    return converted.ok ? sealedAs(name, converted.body, newKeys) : { ok: false, trouble: troubleWith(converted.cannotConvert) };
  }

  /** As much as can be read. A date is the server's word, so it is only given if it is one */
  async function aboutEntry(fields: Fields, title: () => Promise<string>, ...dates: string[]): Promise<About> {
    const date = dates.map(field => fields[field]).find(value => typeof value === 'string' && !Number.isNaN(Date.parse(value))) as string | undefined;
    const read = await title().catch(() => undefined);
    return { ...(read !== undefined && { title: read }), ...(date !== undefined && { date: new Date(date).toISOString() }) };
  }
  const titleOf = (fields: Fields) => async () =>
    getNoteTitle({ content: await opened('content', given(fields, 'content', 'string')), tags: await openedTags(fields).catch(() => []) });

  /** The files of a copy, and the text that names them */
  async function copiedFiles<Of extends OpenedNote | OpenedVersion>(opened: Of): Promise<{ opened: Of; files: ItemCopy['files'] }> {
    const { bytes } = oldKeys[0];
    const files = await Promise.all(opened.attachments.map(async ({ id }) => ({ from: id, to: isUuid(id) ? id : await idFor(bytes, 'file', id) })));
    const names = new Map(files.map(({ from, to }) => [from, to]));
    return {
      files,
      opened: {
        ...opened,
        content: rewriteAttachmentReferences(opened.content, new Map(files.filter(({ from, to }) => from !== to).map(({ from, to }) => [from, to]))),
        attachments: opened.attachments.map(attachment => ({ ...attachment, id: names.get(attachment.id)! })),
      },
    };
  }

  /** Null for what doesn't open or has more wrong with it than its id */
  async function copied<Of extends NoteBody | VersionBody>(make: () => Promise<{ converted: Converted<Of>; files: ItemCopy['files'] }>): Promise<ItemCopy | null> {
    try {
      const { converted, files } = await make();
      return converted.ok && (await sealBody(converted.body, newKeys)) ? { body: converted.body, files } : null;
    } catch (error) {
      if (error instanceof Unopened || error instanceof UnwritableItem) return null;
      throw error;
    }
  }

  /** What every kind has */
  const told = (fields: Fields): Pick<SourceItem, 'entry' | 'nameOfFile'> => ({
    entry: () => entryHash(JSON.stringify(fields)),
    nameOfFile: async file => (await openedFiles(fields).catch(() => [])).find(({ id }) => id === file)?.filename,
  });

  const noteIn = (entry: unknown): SourceItem => {
    const id = idIn(entry, 'id');
    const fields = entry as Fields;
    const copy = (to?: string) => copied(async () => {
      const { opened, files } = await copiedFiles(await openedNote(fields));
      // Without what a server counts, or is made under the new key
      const contents = JSON.stringify({ ...opened, version: undefined, contentHash: undefined, parentHash: undefined, hashChain: undefined });
      return { converted: await convertNote({ ...opened, id: to ?? await idFor(oldKeys[0].bytes, 'note', `${id}\n${contents}`) }, newKeys), files };
    });
    return {
      kind: 'note', id, isGone: false, files: filesOf(fields),
      async seal() {
        const sealed = await sealedFrom({ kind: 'note', id }, () => openedNote(fields), convertNote);
        // What is wrong can be its id, or those of its files
        return !sealed.ok && sealed.trouble.reason === 'badId' && await copy() ? { ...sealed, canCopy: true } : sealed;
      },
      about: () => aboutEntry(fields, titleOf(fields), 'modifiedAt', 'createdAt'),
      ...told(fields),
      copy,
    };
  };

  const versionIn = (entry: unknown): SourceItem => {
    const id = idIn(entry, 'versionKey');
    const noteId = idIn(entry, 'noteId');
    const fields = entry as Fields;
    const number = id.startsWith(`${noteId}:`) ? id.slice(noteId.length + 1) : '';
    const copy = async (to = noteId) => {
      const otherKey = await idFor(oldKeys[0].bytes, 'version', `${to}\n${id}`);
      const made = await copied(async () => {
        const { opened, files } = await copiedFiles(await openedVersion(fields));
        const versionKey = /^\d{1,15}$/.test(number) ? `${to}:${number}` : otherKey;
        return { converted: await convertVersion({ ...opened, noteId: to, versionKey }, newKeys), files };
      });
      return made && { ...made, otherKey, ...(!isToken(typeof fields.contentHash === 'string' ? fields.contentHash : '') && { lacksHash: true as const }) };
    };
    return {
      kind: 'version', id, noteId, isGone: false, files: filesOf(fields),
      seal: () => sealedFrom({ kind: 'version', id }, () => openedVersion(fields), convertVersion),
      about: () => aboutEntry(fields, titleOf(fields), 'createdAt', 'syncedAt'),
      ...told(fields),
      copy,
    };
  };

  const searchIn = (entry: unknown): SourceItem => {
    const id = idIn(entry, 'id');
    const fields = entry as Fields;
    return {
      kind: 'search', id, isGone: false, files: [],
      seal: () => sealedFrom({ kind: 'search', id }, () => openedSearch(fields), convertSearch),
      about: () => aboutEntry(fields, () => opened('name', given(fields, 'name', 'string')), 'modifiedAt', 'createdAt'),
      ...told(fields),
    };
  };

  const deletionIn = (entry: unknown): SourceItem => {
    const id = idIn(entry, 'id');
    const fields = entry as Fields;
    return {
      kind: 'note', id, isGone: true, files: [],
      seal: () => sealedFrom({ kind: 'note', id }, () => openedDeletion(fields), convertDeletion),
      about: () => aboutEntry(fields, async () => { throw new Unopened('content'); }, 'deletedAt'),
      ...told(fields),
    };
  };

  async function openStored(id: string): Promise<{ bytes: Uint8Array; stored: Uint8Array } | null> {
    const stored = await patiently(() => getOldBlob(server, id)).catch(fileTrouble);
    if (!stored) return null;
    const encrypted = encryptedIn(new TextDecoder().decode(stored));
    const entry = () => entryHash(stored);
    if (!encrypted) throw new UnmovableFile({ reason: 'unreadable' }, await entry());
    const bytes = await withAnyKey(async key => new Uint8Array(await cryptoService.decryptBinary(encrypted, key))).catch(async () => {
      throw new UnmovableFile({ reason: 'unreadable' }, await entry());
    });
    return { bytes, stored };
  }

  return {
    countsNotesOnly: true,
    async page(cursor) {
      const page = await patiently(() => pullOldPage(server, cursor, knownFiles));
      // A deletion first: were a server to have a note and its deletion, the note has to win
      const items = [
        ...page.deletions.map(deletionIn), ...page.notes.map(noteIn), ...page.versions.map(versionIn), ...page.savedSearches.map(searchIn),
      ];
      if (page.hasMore && items.length === 0) throw new SealedSyncError('unreadable_reply');
      return { items, nextCursor: page.nextCursor, hasMore: page.hasMore, counted: page.notes.length, ...(page.totalCount !== undefined && { remaining: Math.max(page.totalCount - page.notes.length, 0) }) };
    },
    openFile: async id => (await openStored(id))?.bytes ?? null,
    async file(id) {
      const opened = await openStored(id);
      return opened && { sealed: await sealBlob(newKeys, id, opened.bytes), entry: () => entryHash(opened.stored) };
    },
  };
}

/** Each page has to lead on: a server could have a move go round for ever */
export function leadingOn(): (cursor: string) => string {
  const followed = new Set<string>();
  return cursor => {
    if (followed.has(cursor)) throw new SealedSyncError('unreadable_reply');
    followed.add(cursor);
    return cursor;
  };
}

/** A server of version 1 counts only notes. No account has this many things for each, all in all */
const MOST_FOR_A_NOTE = 100;

/** The pages after a cursor, which come to an end whatever the server says */
export async function* pagesAfter(source: MoveSource, start: string): AsyncGenerator<SourcePage, void, undefined> {
  const on = leadingOn();
  let seen = 0;
  let limit: number | undefined;
  for (let cursor = start, hasMore = true; hasMore;) {
    const page = await source.page(on(cursor));
    limit ??= itemsAtMost((page.remaining ?? 0) + page.counted) * (source.countsNotesOnly ? MOST_FOR_A_NOTE : 1);
    seen += page.items.length;
    if (seen > limit) throw new SealedSyncError('unreadable_reply');
    yield page;
    ({ nextCursor: cursor, hasMore } = page);
  }
}

/**
 * Whether a key opens anything that the server holds, or there is nothing to open. If not, it is
 * another account's, and a move would leave everything behind.
 */
export async function opensAnything(source: MoveSource): Promise<boolean> {
  let hasAny = false;
  for await (const { items } of pagesAfter(source, '')) {
    for (const item of items) {
      if (item.isGone) continue;
      hasAny = true;
      const sealed = await item.seal();
      if (sealed.ok || sealed.trouble.reason !== 'unreadable') return true;
    }
  }
  return !hasAny;
}
