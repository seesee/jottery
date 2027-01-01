/**
 * Between what this client stores and the sealed items of version 2 of the sync protocol:
 * notes, versions, searches, deletions and files. What is stored is encrypted under the local
 * key, and what a body holds is plain, so everything passes through here opened.
 *
 * It reads and writes no storage, and makes no change to an item: storing is for the caller,
 * and so is saying whether an item is sent.
 */

import { AppError } from '../errors';
import type { Attachment, DeletionRecord, Note, NoteVersion, SavedSearch, SealedItem, SealedKind } from '../types';
import { asTimestampString, toIsoTimestamp } from '../utils/timestamps';
import { filesIn } from '../utils/storedAttachments';
import { repairChain } from './chain';
import { cryptoService, decryptExtra, decryptJSON, encryptExtra, encryptStringArray } from './crypto';
import { requireMasterKey } from './keyManager';
import {
  dayExists, isBodyDate, isToken, isUuid, legacyDate, MAX_VERSION, readBody, RefusedBody, writeBody,
  type AttachmentBody, type Body, type BodyRefusal, type DeletionBody, type NoteBody, type SearchBody, type VersionBody,
} from './sealedBody';
import {
  legacyToken, openBlob, openItem, revisionId, SealedDataError, sealBlob, sealItem, type RevisionKind, type SyncKeys,
} from './sealedFormat';
import { acceptedTokenOf } from './syncRepository';

interface Named {
  kind: SealedKind | 'file';
  id: string;
}

/** Something stored that no other client could read, so it can't be sent. It says which field, and never what is in it */
export class UnwritableItem extends AppError implements Named {
  readonly kind: Named['kind'];
  readonly id: string;
  readonly field: string;

  constructor({ kind, id }: Named, field: string) {
    super(`The ${field} of a ${kind} can't be sent`);
    this.name = 'UnwritableItem';
    this.kind = kind;
    this.id = id;
    this.field = field;
  }
}

/** Run a step that fails only because of what the field holds. The error says no more, as the cause may quote it */
async function reading<T>(item: Named, field: string, step: () => Promise<T>): Promise<T> {
  try {
    return await step();
  } catch {
    throw new UnwritableItem(item, field);
  }
}

// ---------------------------------------------------------------- Under the local key

/** Exactly the text that was encrypted. decryptText would drop a byte order mark */
async function decrypt(stored: string, key: CryptoKey): Promise<string> {
  const bytes = await cryptoService.decryptBinary(JSON.parse(stored), key);
  return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
}

const encrypt = async (text: string, key: CryptoKey): Promise<string> =>
  JSON.stringify(await cryptoService.encryptText(text, key));

/** Stored as one list, or by older clients each by itself. If one can't be read, sending the rest would erase it */
async function decryptTags(stored: string[] | undefined, key: CryptoKey): Promise<string[]> {
  const tags = await Promise.all((stored ?? []).map(tag => decryptJSON<unknown>(JSON.parse(tag), key)));
  return tags.flat().filter(tag => typeof tag === 'string');
}

const encryptTags = async (tags: string[], key: CryptoKey): Promise<string[]> =>
  tags.length === 0 ? [] : [JSON.stringify(await encryptStringArray(tags, key))];

// ---------------------------------------------------------------- From what is stored to a body

const DATE_AND_TIME = /^(\d{4}-\d\d-\d\d)[T ](\d\d:\d\d(?::\d\d(?:\.\d+)?)?)$/i;
const HAS_TIMEZONE = /(?:\d:\d\d.*[+-]\d\d:?\d\d(?:\s*\(.*\))?|\d\s*Z|\b(?:UTC?|GMT|[ECMP][SD]T))\s*$/i;

/**
 * The text of a date for Date.parse, which reads one without a timezone in this device's own.
 * Two devices that import one file have to get one time, so it is read in UTC.
 */
function inUtc(stored: string): string {
  const [, day, time] = DATE_AND_TIME.exec(stored) ?? [];
  if (day) return `${day}T${time}Z`;
  // A day by itself is in UTC already
  return HAS_TIMEZONE.test(stored) || /^\d{4}-\d\d-\d\d$/.test(stored) ? stored : `${stored} UTC`;
}

/**
 * A stored date as every client reads it. An import or a backup can have left any spelling that
 * this client understands. One that is no date, or of a day or an hour that doesn't exist, stays
 * as it is, and writeBody refuses it.
 */
function writtenDate(stored: string): string;
function writtenDate(stored: string | undefined): string | undefined;
function writtenDate(stored: string | undefined): string | undefined {
  if (stored === undefined || stored === null) return undefined;
  if (typeof stored !== 'string') return toIsoTimestamp(stored) ?? stored;
  const day = /^\d{4}-\d\d-\d\d/.exec(stored)?.[0];
  // Date.parse makes the next day of 24 o'clock
  if (isBodyDate(stored) || (day && !dayExists(day)) || /(?:^|[^\d:])24:\d\d/.test(stored)) return stored;
  return toIsoTimestamp(inUtc(stored)) ?? stored;
}

/** When a note was made. Unlike its other dates no edit mends this one, so if it can't be read, when it was changed stands in */
function writtenCreation({ id, createdAt, modifiedAt }: Note): string {
  const created = writtenDate(createdAt);
  if (isBodyDate(created)) return created;
  const modified = writtenDate(modifiedAt);
  if (!isBodyDate(modified)) throw new UnwritableItem({ kind: 'note', id }, 'modifiedAt'); // the one that can be mended
  return modified;
}

/** The whole number from 0 to `max` that is nearest to the stored one, or 0 for what is no number */
function writtenCount(stored: unknown, max: number): number {
  const count = typeof stored === 'number' && !Number.isNaN(stored) ? Math.round(stored) : 0;
  return Math.min(Math.max(count, 0), max) + 0; // -0 is 0
}

/** A whole number for a search's place, as near to the stored one as there is */
function writtenOrder(stored: unknown): number {
  const order = typeof stored === 'number' ? Math.round(stored) : 0;
  return Number.isSafeInteger(order) ? order + 0 : 0; // -0 is 0
}

/**
 * The item's token. One without gets the token that every device makes for it, from its date.
 * The names that go into tokens and revs are checked here, before either is made. For a deletion
 * it is the only check, as its body has no id to show that no client would read it.
 */
async function tokenOf(
  item: { kind: SealedKind; id: string },
  contentHash: string | undefined,
  dateField: string,
  date: string,
  keys: SyncKeys
): Promise<string> {
  if (item.kind === 'version') {
    if (/[\n\p{Cs}]/u.test(item.id)) throw new UnwritableItem(item, 'versionKey');
  } else if (!isUuid(item.id)) {
    throw new UnwritableItem(item, 'id');
  }
  return contentHash || reading(item, dateField, () => legacyToken(keys, item.kind, item.id, legacyDate(asTimestampString(date))));
}

const attachmentBodyOf = async ({ id, filename, mimeType, size, extra }: Attachment, key: CryptoKey): Promise<AttachmentBody> => ({
  id, filename: await decrypt(filename, key), mimeType, size: writtenCount(size, Number.MAX_SAFE_INTEGER), extra: await decryptExtra(extra, key),
});

/** Whether all that is known of a file can be read, without which no note that names it can be sealed */
export async function isReadableAttachment(attachment: Attachment, key: CryptoKey): Promise<boolean> {
  return attachmentBodyOf(attachment, key).then(() => true, () => false);
}

/** What a note and a version both have */
async function contentsOf(item: Named, stored: Note | NoteVersion, key: CryptoKey) {
  return {
    content: await reading(item, 'content', () => decrypt(stored.content, key)),
    tags: await reading(item, 'tags', () => decryptTags(stored.tags, key)),
    attachments: await reading(item, 'attachments', () => Promise.all((stored.attachments ?? []).map(attachment => attachmentBodyOf(attachment, key)))),
    wordWrap: stored.wordWrap,
    // An empty name is none
    syntaxLanguage: stored.syntaxLanguage || undefined,
    color: stored.color || undefined,
    version: writtenCount(stored.version, MAX_VERSION),
    parentHash: stored.parentHash || undefined,
    extra: await reading(item, 'extra', () => decryptExtra(stored.extra, key)),
  };
}

/**
 * Make sure that everything a person put into a note can be read: a new token on the rest would
 * remove what can't be, everywhere.
 * @throws UnwritableItem that names the field
 */
export async function requireReadable(note: Note): Promise<void> {
  await contentsOf({ kind: 'note', id: note.id }, note, requireMasterKey());
}

/** The item's chain, with its token first and what it was built on somewhere in it: an edit from before tokens may have dropped that */
function chainOf(item: Note | SavedSearch, contentHash: string): string[] {
  const { parentHash, hashChain } = item;
  return repairChain({ contentHash, parentHash, hashChain, acceptedToken: acceptedTokenOf({ ...item, contentHash }) });
}

export async function bodyOfNote(note: Note, keys: SyncKeys): Promise<NoteBody> {
  const key = requireMasterKey();
  const item = { kind: 'note', id: note.id } as const;
  const contentHash = await tokenOf(item, note.contentHash, 'modifiedAt', note.modifiedAt, keys);
  return {
    type: 'note',
    id: note.id,
    ...await contentsOf(item, note, key),
    createdAt: writtenCreation(note),
    modifiedAt: writtenDate(note.modifiedAt),
    pinned: !!note.pinned,
    archived: !!note.archived,
    archivedAt: writtenDate(note.archivedAt),
    locked: !!note.locked,
    lockedAt: writtenDate(note.lockedAt),
    deleted: !!note.deleted,
    deletedAt: writtenDate(note.deletedAt),
    contentHash,
    hashChain: chainOf(note, contentHash),
  };
}

export async function bodyOfVersion(version: NoteVersion, keys: SyncKeys): Promise<VersionBody> {
  const key = requireMasterKey();
  const item = { kind: 'version', id: version.versionKey } as const;
  return {
    type: 'version',
    versionKey: version.versionKey,
    noteId: version.noteId,
    ...await contentsOf(item, version, key),
    createdAt: writtenDate(version.createdAt),
    syncedAt: writtenDate(version.syncedAt ?? version.createdAt),
    reason: version.reason,
    contentHash: await tokenOf(item, version.contentHash, 'createdAt', version.createdAt, keys),
  };
}

export async function bodyOfSearch(search: SavedSearch, keys: SyncKeys): Promise<SearchBody> {
  const key = requireMasterKey();
  const item = { kind: 'search', id: search.id } as const;
  const contentHash = await tokenOf(item, search.contentHash, 'modifiedAt', search.modifiedAt, keys);
  return {
    type: 'search',
    id: search.id,
    name: await reading(item, 'name', () => decrypt(search.name, key)),
    query: await reading(item, 'query', () => decrypt(search.query, key)),
    order: writtenOrder(search.order),
    createdAt: writtenDate(search.createdAt),
    modifiedAt: writtenDate(search.modifiedAt),
    deleted: !!search.deleted,
    deletedAt: writtenDate(search.deletedAt),
    version: writtenCount(search.version, MAX_VERSION),
    contentHash,
    hashChain: chainOf(search, contentHash),
    extra: await reading(item, 'extra', () => decryptExtra(search.extra, key)),
  };
}

export async function bodyOfDeletion(deletion: DeletionRecord, keys: SyncKeys): Promise<DeletionBody> {
  const item = { kind: deletion.kind ?? 'note', id: deletion.id };
  const contentHash = await tokenOf(item, deletion.token, 'deletedAt', deletion.deletedAt, keys);
  return {
    type: 'deletion',
    gone: true,
    deletedAt: writtenDate(deletion.deletedAt),
    contentHash,
    hashChain: repairChain({ contentHash, hashChain: deletion.chain, acceptedToken: deletion.acceptedToken }),
    extra: {},
  };
}

// ---------------------------------------------------------------- From a body to what is stored

/** What a note and a version both have, encrypted. A file and its thumbnail stay where this device keeps them */
async function storedContents(body: NoteBody | VersionBody, key: CryptoKey, heldAttachments?: Attachment[]) {
  const held = filesIn(heldAttachments);
  return {
    content: await encrypt(body.content, key),
    tags: await encryptTags(body.tags, key),
    attachments: await Promise.all(body.attachments.map(async ({ id, filename, mimeType, size, extra }): Promise<Attachment> => {
      const own = held.find(attachment => attachment.id === id);
      const encryptedExtra = await encryptExtra(extra, key);
      return {
        id,
        filename: await encrypt(filename, key),
        mimeType,
        size,
        data: own?.data ?? id,
        ...(own?.thumbnailData && { thumbnailData: own.thumbnailData }),
        ...(encryptedExtra && { extra: encryptedExtra }),
      };
    })),
    version: body.version,
    wordWrap: body.wordWrap,
    syntaxLanguage: body.syntaxLanguage,
    color: body.color,
    contentHash: body.contentHash,
    parentHash: body.parentHash ?? null,
    extra: await encryptExtra(body.extra, key),
  };
}

/** Another device may keep a longer one */
const storedChain = ({ contentHash, hashChain }: { contentHash: string; hashChain: string[] }) => repairChain({ contentHash, hashChain });

/**
 * The note that a body describes, as it is stored here. An optional field that it doesn't have
 * is absent. Nothing says yet that a server has it, so until the caller does, it counts as unsent.
 * @param held - The one with its id that this device has, whose own settings it keeps
 */
export async function noteFrom(body: NoteBody, held?: Note): Promise<Note> {
  const key = requireMasterKey();
  // It has been in the bin since then only if that is the same time in the bin
  const isSameBin = !!held?.deleted && body.deleted && !!held.deletedAt && !!body.deletedAt
    && Date.parse(held.deletedAt) === Date.parse(body.deletedAt);
  return {
    id: body.id,
    createdAt: body.createdAt,
    modifiedAt: body.modifiedAt,
    ...await storedContents(body, key, held?.attachments),
    pinned: body.pinned,
    archived: body.archived,
    archivedAt: body.archivedAt,
    locked: body.locked,
    lockedAt: body.lockedAt,
    deleted: body.deleted,
    deletedAt: body.deletedAt,
    hashChain: storedChain(body),
    showPreview: held?.showPreview ?? false,
    ...(isSameBin && held.binnedAt && { binnedAt: held.binnedAt }),
  };
}

export async function versionFrom(body: VersionBody, held?: NoteVersion): Promise<NoteVersion> {
  const key = requireMasterKey();
  return {
    versionKey: body.versionKey,
    noteId: body.noteId,
    createdAt: body.createdAt,
    syncedAt: body.syncedAt,
    ...await storedContents(body, key, held?.attachments),
    showPreview: held?.showPreview,
    // Another client's own reason is kept, though this one has no name for it
    reason: body.reason as NoteVersion['reason'],
  };
}

/** A search has nothing that is only this device's */
export async function searchFrom(body: SearchBody): Promise<SavedSearch> {
  const key = requireMasterKey();
  const hashChain = storedChain(body);
  return {
    id: body.id,
    name: await encrypt(body.name, key),
    query: await encrypt(body.query, key),
    order: body.order,
    createdAt: body.createdAt,
    modifiedAt: body.modifiedAt,
    deleted: body.deleted,
    deletedAt: body.deletedAt,
    version: body.version,
    contentHash: body.contentHash,
    parentHash: hashChain[1] ?? null, // The body has no field for it
    hashChain,
    extra: await encryptExtra(body.extra, key),
  };
}

/** The record of a deletion that a server has. It is never sent again, so fields not known here aren't kept */
export function deletionFrom({ kind, id }: { kind: RevisionKind; id: string }, body: DeletionBody): DeletionRecord {
  return { id, deletedAt: body.deletedAt, synced: true, kind, token: body.contentHash, chain: storedChain(body) };
}

// ---------------------------------------------------------------- Sealing and opening

/** What the server is told of an item is worked out here, from its body alone */
async function seal(name: { kind: SealedKind; id: string }, body: Body, keys: SyncKeys, nonce?: Uint8Array): Promise<SealedItem> {
  let written: string;
  try {
    // sealItem takes the text, and encodes it again
    written = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(writeBody(body));
  } catch (error) {
    if (!(error instanceof RefusedBody)) throw error;
    // A body as a whole is refused only for what a later version put into it
    throw new UnwritableItem(name, error.refusal.reason === 'field' ? error.refusal.field : 'extra');
  }

  // A version is known by the state of the note that it holds
  const [revKind, revId]: [RevisionKind, string] = body.type === 'version'
    ? ['note', body.noteId]
    : [name.kind === 'search' ? 'search' : 'note', name.id];
  const revOf = (token: string) => revisionId(keys, revKind, revId, token);
  const rev = await revOf(body.contentHash);
  const earlier = body.type === 'version' ? [] : body.hashChain.slice(1).filter(isToken);

  return {
    ...name,
    noteId: body.type === 'version' ? body.noteId : null,
    rev,
    ancestors: await Promise.all(earlier.map(revOf)),
    blobs: 'attachments' in body ? body.attachments.map(({ id }) => id) : [],
    gone: body.type === 'deletion',
    // Every other name is a UUID by now, but a body that was given can have any text in a version's
    data: await reading(name, body.type === 'version' ? 'versionKey' : 'id', () => sealItem(keys, { ...name, rev }, written, nonce)),
  };
}

/**
 * Seal a note, a version or a search to send it. Throws an UnwritableItem if no client could
 * read it.
 * @param nonce - Only in tests: using one twice under a key gives the text away
 */
export function sealBody(body: NoteBody | VersionBody | SearchBody, keys: SyncKeys, nonce?: Uint8Array): Promise<SealedItem> {
  return seal({ kind: body.type, id: body.type === 'version' ? body.versionKey : body.id }, body, keys, nonce);
}

export async function sealDeletion(deletion: DeletionRecord, keys: SyncKeys, nonce?: Uint8Array): Promise<SealedItem> {
  return seal({ kind: deletion.kind ?? 'note', id: deletion.id }, await bodyOfDeletion(deletion, keys), keys, nonce);
}

/** The same of a deletion whose body is at hand, as a move has it */
export function sealDeletionBody(name: { kind: RevisionKind; id: string }, body: DeletionBody, keys: SyncKeys): Promise<SealedItem> {
  return seal(name, body, keys);
}

/** Whether this client knows what an item is. A pull passes over the rest */
export function isKnownKind(item: SealedItem): item is SealedItem & { kind: SealedKind } {
  return item.kind === 'note' || item.kind === 'version' || item.kind === 'search';
}

/** `sealed`: it doesn't open under this key, as that revision of that item */
export type OpeningRefusal = BodyRefusal | { reason: 'sealed' };

/** Open an item from a server, and check that it is what it says. Only the body is to be acted on */
export async function openSealed(
  { kind, id, rev, data }: SealedItem & { kind: SealedKind },
  keys: SyncKeys
): Promise<{ ok: true; body: Body } | { ok: false; refusal: OpeningRefusal }> {
  let text: string;
  try {
    text = await openItem(keys, { kind, id, rev }, data);
  } catch (error) {
    if (error instanceof SealedDataError) return { ok: false, refusal: { reason: 'sealed' } };
    throw error;
  }
  return readBody({ kind, id, rev }, new TextEncoder().encode(text), keys);
}

/**
 * Seal a file as it is stored here.
 * @param nonce - Only in tests, as for sealBody
 */
export async function sealFile(id: string, stored: ArrayBuffer, keys: SyncKeys, nonce?: Uint8Array): Promise<Uint8Array> {
  const key = requireMasterKey();
  const bytes = await reading({ kind: 'file', id }, 'data', () =>
    cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(stored)), key));
  return sealBlob(keys, id, new Uint8Array(bytes), nonce);
}

/** A fetched file as it is stored here. Throws a SealedDataError for one that doesn't open: that isn't the same as having none */
export async function fileFrom(id: string, sealed: Uint8Array, keys: SyncKeys): Promise<ArrayBuffer> {
  const key = requireMasterKey();
  const bytes = await openBlob(keys, id, sealed);
  const encrypted = await cryptoService.encryptBinary(bytes.buffer as ArrayBuffer, key);
  return new TextEncoder().encode(JSON.stringify(encrypted)).buffer as ArrayBuffer;
}
