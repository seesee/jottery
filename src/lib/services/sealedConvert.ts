/**
 * Moving an account to sealed sync: from an item of version 1, once it is decrypted, to the body
 * that is sealed. docs/sealed-convert-fixture.json is the contract with the other clients, and says
 * what a decrypted item is: all as the server sent it, so before any check of today's pull.
 *
 * What version 1 let through is put right here, and only here. Then the item is stored as any other,
 * in memory, and sealedItems.ts makes its body, so that there is one way of making them.
 *
 * Nothing calls this until sealed sync is switched on
 * (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
 */

import type { Attachment, NoteVersion } from '../types';
import { cryptoService, encryptStringArray } from './crypto';
import { requireMasterKey } from './keyManager';
import { isToken, isUuid, isVersionKeyOf, type DeletionBody, type NoteBody, type SearchBody, type VersionBody } from './sealedBody';
import type { SyncKeys } from './sealedFormat';
import { bodyOfDeletion, bodyOfNote, bodyOfSearch, bodyOfVersion, UnwritableItem } from './sealedItems';
import { readOldDate, tokenBeforeJoining, type OldItem } from './sealedJoinRules';

// ---------------------------------------------------------------- Decrypted items of version 1

/** In version 1, null is as good as missing */
type Maybe<T> = T | null | undefined;

export interface OpenedAttachment {
  id: string;
  filename: string; // decrypted
  mimeType: string;
  size: number;
}

/** What a note and a version both have */
interface OpenedContents {
  version: number;
  createdAt: string;
  content: string; // decrypted
  tags: string[]; // decrypted, in one list
  attachments: OpenedAttachment[];
  syntaxLanguage?: Maybe<string>;
  wordWrap?: Maybe<boolean>;
  color?: Maybe<string>;
  contentHash?: Maybe<string>;
  parentHash?: Maybe<string>;
}

export interface OpenedNote extends OpenedContents {
  id: string;
  modifiedAt: string;
  pinned?: Maybe<boolean>;
  archived?: Maybe<boolean>;
  archivedAt?: Maybe<string>;
  locked?: Maybe<boolean>;
  lockedAt?: Maybe<string>;
  deleted?: Maybe<boolean>;
  deletedAt?: Maybe<string>;
  hashChain?: Maybe<string[]>;
}

export interface OpenedVersion extends OpenedContents {
  versionKey: string;
  noteId: string;
  syncedAt?: Maybe<string>;
  reason?: Maybe<string>;
}

export interface OpenedSearch {
  id: string;
  name: string; // decrypted
  query: string; // decrypted
  order?: Maybe<number>;
  createdAt: string;
  modifiedAt: string;
  deleted?: Maybe<boolean>;
  deletedAt?: Maybe<string>;
  version: number;
}

/** Of a note that was deleted for good */
export interface OpenedDeletion {
  id: string;
  deletedAt: string;
}

/** Which field stands in the way. Never what is in it */
export type Converted<Of> = { ok: true; body: Of } | { ok: false; cannotConvert: string };

// ---------------------------------------------------------------- Putting right

const MAX_VERSION_KEY_BYTES = 200; // the server takes no longer id

/** The item can't be converted because of this field */
class Unconvertible extends Error {
  constructor(readonly field: string) {
    super(`The ${field} can't be converted`);
  }
}

function requireField(isRight: boolean, field: string): void {
  if (!isRight) throw new Unconvertible(field);
}

async function converted<Of>(convert: () => Promise<Of>): Promise<Converted<Of>> {
  try {
    return { ok: true, body: await convert() };
  } catch (error) {
    if (error instanceof Unconvertible || error instanceof UnwritableItem) return { ok: false, cannotConvert: error.field };
    throw error;
  }
}

function isVersionKey(noteId: string, versionKey: string): boolean {
  return isVersionKeyOf(noteId, versionKey)
    && new TextEncoder().encode(versionKey).length <= MAX_VERSION_KEY_BYTES
    && !/\p{Cc}/u.test(versionKey);
}

/** The first date that can be read. A wrong date loses less than leaving out the item */
function firstReadable(field: string, ...dates: Maybe<string>[]): string {
  const read = dates.map(readOldDate).find(date => date !== undefined);
  if (read === undefined) throw new Unconvertible(field);
  return read;
}

const encrypt = async (text: string): Promise<string> => JSON.stringify(await cryptoService.encryptText(text, requireMasterKey()));

const tokenIn = (value: Maybe<string>): string | undefined => (value && isToken(value) ? value : undefined);

/** The token that every device makes for an item without a hash. `written` is the date its body gets */
async function madeToken(item: OldItem, written: string, keys: SyncKeys): Promise<string | undefined> {
  return await tokenBeforeJoining(item, keys) ?? await tokenBeforeJoining({ ...item, date: written }, keys) ?? undefined;
}

/** What a note and a version both have, as it is stored here */
async function storedContents(item: OpenedContents) {
  // Left out, a file would be gone from its note without a word
  requireField(item.attachments.every(({ id }) => isUuid(id)), 'attachments');
  return {
    version: item.version,
    content: await encrypt(item.content),
    tags: item.tags.length === 0 ? [] : [JSON.stringify(await encryptStringArray(item.tags, requireMasterKey()))],
    attachments: await Promise.all(item.attachments.map(async ({ id, filename, mimeType, size }): Promise<Attachment> =>
      ({ id, filename: await encrypt(filename), mimeType, size, data: id }))),
    syntaxLanguage: item.syntaxLanguage ?? undefined,
    wordWrap: item.wordWrap ?? undefined,
    color: item.color ?? undefined,
    parentHash: tokenIn(item.parentHash),
  };
}

// ---------------------------------------------------------------- Converting

export function convertNote(note: OpenedNote, keys: SyncKeys): Promise<Converted<NoteBody>> {
  return converted(async () => {
    requireField(isUuid(note.id), 'id');
    const contents = await storedContents(note);
    const modifiedAt = firstReadable('modifiedAt', note.modifiedAt, note.createdAt);
    const hash = tokenIn(note.contentHash);
    return bodyOfNote({
      ...contents,
      id: note.id,
      createdAt: firstReadable('createdAt', note.createdAt, note.modifiedAt),
      modifiedAt,
      pinned: !!note.pinned,
      archived: !!note.archived,
      archivedAt: readOldDate(note.archivedAt),
      locked: !!note.locked,
      lockedAt: readOldDate(note.lockedAt),
      deleted: !!note.deleted,
      deletedAt: readOldDate(note.deletedAt),
      contentHash: hash ?? await madeToken({ kind: 'note', id: note.id, date: note.modifiedAt }, modifiedAt, keys),
      // The chain of a made token holds just that
      parentHash: hash ? contents.parentHash : undefined,
      hashChain: hash ? note.hashChain?.filter(isToken) : undefined,
    }, keys);
  });
}

export function convertVersion(version: OpenedVersion, keys: SyncKeys): Promise<Converted<VersionBody>> {
  return converted(async () => {
    const { versionKey, noteId } = version;
    requireField(isUuid(noteId), 'noteId');
    requireField(isVersionKey(noteId, versionKey), 'versionKey');
    const contents = await storedContents(version);
    const createdAt = firstReadable('createdAt', version.createdAt, version.syncedAt);
    return bodyOfVersion({
      ...contents,
      versionKey,
      noteId,
      createdAt,
      syncedAt: firstReadable('syncedAt', version.syncedAt, version.createdAt),
      reason: (version.reason || 'sync') as NoteVersion['reason'],
      contentHash: tokenIn(version.contentHash) ?? await madeToken({ kind: 'version', id: versionKey, date: version.createdAt }, createdAt, keys),
    }, keys);
  });
}

export function convertSearch(search: OpenedSearch, keys: SyncKeys): Promise<Converted<SearchBody>> {
  return converted(async () => {
    requireField(isUuid(search.id), 'id');
    const modifiedAt = firstReadable('modifiedAt', search.modifiedAt, search.createdAt);
    return bodyOfSearch({
      id: search.id,
      name: await encrypt(search.name),
      query: await encrypt(search.query),
      order: search.order ?? 0,
      createdAt: firstReadable('createdAt', search.createdAt, search.modifiedAt),
      modifiedAt,
      deleted: !!search.deleted,
      deletedAt: readOldDate(search.deletedAt),
      version: search.version,
      contentHash: await madeToken({ kind: 'search', id: search.id, date: search.modifiedAt }, modifiedAt, keys),
    }, keys);
  });
}

export function convertDeletion({ id, deletedAt }: OpenedDeletion, keys: SyncKeys): Promise<Converted<DeletionBody>> {
  return converted(async () => {
    requireField(isUuid(id), 'id');
    const written = firstReadable('deletedAt', deletedAt);
    const token = await madeToken({ kind: 'note', id, date: deletedAt }, written, keys);
    return bodyOfDeletion({ kind: 'note', id, deletedAt: written, token, synced: false }, keys);
  });
}
