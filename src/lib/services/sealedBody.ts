/**
 * The JSON inside a sealed item: reading and writing the body of a note, a version, a search or a
 * deletion. docs/sealed-body-fixture.json is the contract with the other clients: every field, its
 * default, and what is refused.
 *
 * A refused body is never stored, so refusing locks the item out of sync. Only what would be unsafe
 * or meaningless to store is refused. What only affects how a note looks, or where a search stands, is
 * dropped instead.
 *
 * Fields this client doesn't know are kept in `extra` and written back, so that a later version can
 * add one without losing it here.
 */

import { revisionId, type SyncKeys } from './sealedFormat';

export type JsonValue = null | boolean | number | string | JsonValue[] | JsonObject;
export type JsonObject = { [name: string]: JsonValue };
export type BodyKind = 'note' | 'version' | 'search';

/**
 * The item a body came from, by what the server calls it. The server also gives a version's noteId,
 * which is for its own use: clients go by the one in the body
 */
export interface BodyItem {
  kind: BodyKind;
  id: string;
  rev: string;
}

export type BodyRefusal =
  | { reason: 'unreadable' } // not a JSON object in UTF-8 that every client can hold
  | { reason: 'field'; field: string } // missing or not allowed
  | { reason: 'wrongItem' } // the genuine body of another item
  | { reason: 'wrongRevision' }; // not what the item's rev was made from

/** Why a body isn't read or written. It never says what the value was, only the field */
export class RefusedBody extends Error {
  readonly refusal: BodyRefusal;
  constructor(refusal: BodyRefusal) {
    super(refusal.reason === 'field' ? `${refusal.field} is missing or not allowed` : refusal.reason);
    this.refusal = refusal;
  }
}

/** A value that isn't allowed in its field */
class BadValue extends Error {}

// ---------------------------------------------------------------- Types of field

type Read<T> = (value: JsonValue | undefined) => T;

const MAX_CHAIN_ENTRIES = 1_000;
export const MAX_VERSION = 2_147_483_647; // the TUI holds a version in 32 bits
const FALLBACK_MIME_TYPE = 'application/octet-stream';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const DATE = /^(\d{4}-\d\d-\d\d)T([01]\d|2[0-3]):[0-5]\d:[0-5]\d(\.\d{1,9})?(Z|[+-]([01]\d|2[0-3]):[0-5]\d)$/;
const TOKEN = /^[A-Za-z0-9+/=_-]{16,128}$/;
const NAME = /^[A-Za-z0-9][A-Za-z0-9+#._-]{0,63}$/;
const MIME = /^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*\/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*(;[A-Za-z0-9!#$&^_.+ =",;/:-]*)?$/;
const MAX_MIME_LENGTH = 255;

const text: Read<string> = value => {
  if (typeof value !== 'string') throw new BadValue();
  return value;
};

const flag: Read<boolean> = value => {
  if (typeof value !== 'boolean') throw new BadValue();
  return value;
};

const matching =
  (pattern: RegExp): Read<string> =>
  value => {
    const read = text(value);
    if (!pattern.test(read)) throw new BadValue();
    return read;
  };

const whole =
  (min: number, max: number): Read<number> =>
  value => {
    if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) throw new BadValue();
    return value + 0; // -0 is 0
  };

const list = (value: JsonValue | undefined): JsonValue[] => {
  if (!Array.isArray(value)) throw new BadValue();
  return value;
};

/** Null is as good as absent */
const optional =
  <T>(read: Read<T>): Read<T | undefined> =>
  value =>
    value === undefined || value === null ? undefined : read(value);

const or =
  <T>(read: Read<T | undefined>, standIn: T): Read<T> =>
  value =>
    read(value) ?? standIn;

/** Where a search stands. A number that is no place is dropped, not refused */
const place: Read<number | undefined> = value => {
  const read = optional(entry => {
    if (typeof entry !== 'number') throw new BadValue();
    return entry;
  })(value);
  return Number.isSafeInteger(read) ? read! + 0 : undefined; // -0 is 0
};

/** Text that is dropped, not refused, if it isn't what it should be */
const ifFit =
  (fits: (value: string) => boolean): Read<string | undefined> =>
  value => {
    const read = optional(text)(value);
    return read !== undefined && fits(read) ? read : undefined;
  };

const uuid = matching(UUID);
const token = matching(TOKEN);

/** Kept as written. Date.parse alone would take 30 February, other spellings, and no timezone */
const date: Read<string> = value => {
  const read = text(value);
  const day = DATE.exec(read)?.[1];
  if (!day || !dayExists(day)) throw new BadValue();
  // The TUI writes a date in UTC, where the year still has to have four digits
  const year = new Date(read).getUTCFullYear();
  if (year < 1 || year > 9999) throw new BadValue();
  return read;
};

/** Whether a body can hold this date as it is written */
export function isBodyDate(value: string): boolean {
  try {
    return date(value) === value;
  } catch {
    return false;
  }
}

/**
 * A stored date for a legacy token, which every device has to make alike, though each client
 * writes the same time in its own way: in UTC, cut to milliseconds. A date that not every client
 * reads goes in as its text, as reading it here could depend on this device's timezone.
 */
export function legacyDate(stored: string): string {
  // Cut as text, as Date may round what it can't hold
  return isBodyDate(stored) ? new Date(stored.replace(/(\.\d{3})\d+/, '$1')).toISOString() : stored;
}

/** Whether it can be the id of a note, a search or a file */
export const isUuid = (value: string): boolean => UUID.test(value);

/** Whether a reader keeps this entry of a chain */
export const isToken = (value: string): boolean => TOKEN.test(value);

/** Date.parse takes 30 February for a day in March */
export function dayExists(day: string): boolean {
  const start = new Date(`${day}T00:00:00Z`);
  return !Number.isNaN(start.getTime()) && start.toISOString().startsWith(day);
}

// `in` finds inherited names, which are unsafe as lookup keys
const name = ifFit(value => NAME.test(value) && !(value in {}));
const parent = ifFit(value => TOKEN.test(value));
const mime = ifFit(value => value.length <= MAX_MIME_LENGTH && MIME.test(value));

/** Whether it starts with the item's own token is tested once that is known */
const chain: Read<string[]> = value => {
  const entries = list(value).map(text);
  if (entries.length > MAX_CHAIN_ENTRIES) throw new BadValue();
  return entries;
};

const literallyTrue: Read<true> = value => {
  if (value !== true) throw new BadValue();
  return true;
};

// ---------------------------------------------------------------- Fields

type Fields = Record<string, Read<unknown>>;
type Values<F extends Fields> = { [K in keyof F]: ReturnType<F[K]> };
type Extra = { extra: JsonObject };

// Tables, so that reading and writing can't disagree about what is known. They are in the order
// of the fixture's, which is also the order in which a refusal names the first bad one
const ATTACHMENT = {
  id: uuid,
  filename: text,
  mimeType: or(mime, FALLBACK_MIME_TYPE),
  size: whole(0, Number.MAX_SAFE_INTEGER),
} satisfies Fields;

export type AttachmentBody = Values<typeof ATTACHMENT> & Extra;

const attachments: Read<AttachmentBody[]> = value =>
  list(value).map(entry => {
    if (!isObject(entry)) throw new BadValue();
    return readFields(ATTACHMENT, entry);
  });

const NOTE = {
  id: uuid,
  createdAt: date,
  modifiedAt: date,
  content: text,
  tags: value => list(value).map(text),
  attachments,
  pinned: or(optional(flag), false),
  archived: or(optional(flag), false),
  archivedAt: optional(date),
  locked: or(optional(flag), false),
  lockedAt: optional(date),
  deleted: or(optional(flag), false),
  deletedAt: optional(date),
  version: whole(0, MAX_VERSION),
  wordWrap: optional(flag),
  syntaxLanguage: name,
  color: name,
  contentHash: token,
  parentHash: parent,
  hashChain: chain,
} satisfies Fields;

const VERSION = {
  versionKey: text,
  noteId: uuid,
  version: whole(0, MAX_VERSION),
  createdAt: date,
  syncedAt: optional(date),
  content: text,
  tags: value => list(value).map(text),
  attachments,
  syntaxLanguage: name,
  wordWrap: optional(flag),
  color: name,
  reason: or(name, 'sync'),
  contentHash: token,
  parentHash: parent,
} satisfies Fields;

const SEARCH = {
  id: uuid,
  name: text,
  query: text,
  order: or(place, 0),
  createdAt: date,
  modifiedAt: date,
  deleted: or(optional(flag), false),
  deletedAt: optional(date),
  version: whole(0, MAX_VERSION),
  contentHash: token,
  hashChain: chain,
} satisfies Fields;

const DELETION = {
  gone: literallyTrue,
  deletedAt: date,
  contentHash: token,
  hashChain: chain,
} satisfies Fields;

export type NoteBody = { type: 'note' } & Values<typeof NOTE> & Extra;
export type VersionBody = { type: 'version' } & Omit<Values<typeof VERSION>, 'syncedAt'> & { syncedAt: string } & Extra;
export type SearchBody = { type: 'search' } & Values<typeof SEARCH> & Extra;
/** Of a note or a search that was deleted for good */
export type DeletionBody = { type: 'deletion' } & Values<typeof DELETION> & Extra;
export type Body = NoteBody | VersionBody | SearchBody | DeletionBody;

const FIELDS = { note: NOTE, version: VERSION, search: SEARCH, deletion: DELETION } satisfies Record<Body['type'], Fields>;

// ---------------------------------------------------------------- Reading

const byName = ([a]: [string, unknown], [b]: [string, unknown]): number => (a < b ? -1 : 1);

function isObject(value: JsonValue): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readFields<F extends Fields>(fields: F, { ...rest }: JsonObject): Values<F> & Extra {
  const read: Record<string, unknown> = {};
  for (const [field, readField] of Object.entries(fields)) {
    try {
      read[field] = readField(rest[field]);
    } catch {
      throw new RefusedBody({ reason: 'field', field });
    }
    delete rest[field];
  }
  return { ...(read as Values<F>), extra: sorted(rest) as JsonObject };
}

/** With the fields sorted by name, at every depth: they are compared and stored as text, and each client writes its own order */
function sorted(value: JsonValue): JsonValue {
  if (Array.isArray(value)) return value.map(sorted);
  if (!isObject(value)) return value;
  return Object.fromEntries(Object.entries(value).sort(byName).map(([field, inner]) => [field, sorted(inner)]));
}

const badField = (field: string) => new RefusedBody({ reason: 'field', field });

/** A chain that starts with the token, without the entries that are no tokens */
function ownChain({ contentHash, hashChain }: { contentHash: string; hashChain: string[] }): string[] {
  if (hashChain[0] !== contentHash) throw badField('hashChain');
  return hashChain.filter(entry => TOKEN.test(entry));
}

// How deep the TUI's JSON reader goes, the body itself included
const MAX_DEPTH = 127;

/** Whether the TUI and iOS can hold it too: JSON.parse also takes halves of surrogate pairs, and 1e400 as Infinity */
function isPortable(value: JsonValue, depth = 1): boolean {
  if (typeof value === 'string') return isWellFormed(value);
  if (typeof value === 'number') return Number.isFinite(value);
  if (typeof value !== 'object' || value === null) return true;
  if (depth > MAX_DEPTH) return false;
  if (Array.isArray(value)) return value.every(entry => isPortable(entry, depth + 1));
  return Object.entries(value).every(([key, entry]) => isWellFormed(key) && isPortable(entry, depth + 1));
}

// With the u flag a whole pair is one character, so this finds only halves
const isWellFormed = (value: string) => !/\p{Surrogate}/u.test(value);

function parse(bytes: Uint8Array): JsonObject {
  try {
    // A byte order mark stays, and is then refused as JSON
    const json: JsonValue = JSON.parse(new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes));
    if (isObject(json) && isPortable(json)) return json;
  } catch {
    // Refused below
  }
  throw new RefusedBody({ reason: 'unreadable' });
}

/** Whether a version of a note can have this key: a UUID, or anything that starts with the note's id and a colon */
export function isVersionKeyOf(noteId: string, versionKey: string): boolean {
  return UUID.test(versionKey) || versionKey.startsWith(`${noteId}:`);
}

/** The body, by itself: whether it is that of the item it came from is for readBody to say */
function decode(kind: BodyKind, bytes: Uint8Array): Body {
  const json = parse(bytes);
  const gone = Object.hasOwn(json, 'gone');

  if (kind === 'version') {
    if (gone) throw badField('gone'); // a version goes with its note
    const read = readFields(VERSION, json);
    if (!isVersionKeyOf(read.noteId, read.versionKey)) throw badField('versionKey');
    return { type: kind, ...read, syncedAt: read.syncedAt ?? read.createdAt };
  }

  const read: NoteBody | SearchBody | DeletionBody = gone
    ? { type: 'deletion', ...readFields(DELETION, json) }
    : kind === 'note'
      ? { type: kind, ...readFields(NOTE, json) }
      : { type: kind, ...readFields(SEARCH, json) };
  return { ...read, hashChain: ownChain(read) };
}

function isBodyOf({ id }: BodyItem, body: Body): boolean {
  if (body.type === 'version') return body.versionKey === id;
  // A deletion has no id: its rev is made from the item's
  return body.type === 'deletion' ? UUID.test(id) : body.id === id;
}

/** Read an opened item. Whatever the server or another device wrote, this doesn't throw */
export async function readBody(
  item: BodyItem,
  bytes: Uint8Array,
  keys: SyncKeys
): Promise<{ ok: true; body: Body } | { ok: false; refusal: BodyRefusal }> {
  try {
    const body = decode(item.kind, bytes);
    if (!isBodyOf(item, body)) throw new RefusedBody({ reason: 'wrongItem' });
    // A version has that of the state it holds
    const rev =
      body.type === 'version'
        ? await revisionId(keys, 'note', body.noteId, body.contentHash)
        : await revisionId(keys, item.kind === 'search' ? 'search' : 'note', item.id, body.contentHash);
    if (rev !== item.rev) throw new RefusedBody({ reason: 'wrongRevision' });
    return { ok: true, body };
  } catch (error) {
    if (error instanceof RefusedBody) return { ok: false, refusal: error.refusal };
    throw error;
  }
}

// ---------------------------------------------------------------- Writing

/** A body of this device's as every client reads it. Throws as writeBody does */
export const asRead = <Own extends NoteBody | VersionBody | SearchBody>(body: Own): Own => decode(body.type, writeBody(body)) as Own;

/**
 * Sorted by name, as the TUI and iOS write them: docs/sealed-convert-fixture.json has the bytes.
 * Fields not known here are written back. They can't stand in for a known one that is absent.
 */
function writeFields(fields: Fields, { extra, ...values }: Extra): Record<string, unknown> {
  const known = values as Record<string, unknown>;
  const unknown = Object.entries(extra).filter(([field]) => !Object.hasOwn(fields, field));
  // stringify leaves out what is undefined
  const written = [...Object.keys(fields).map((field): [string, unknown] => [field, known[field]]), ...unknown];
  return Object.fromEntries(written.sort(byName));
}

/** Half a surrogate pair, which no client would read back, becomes U+FFFD */
function toJson(written: Record<string, unknown>): string {
  const json = JSON.stringify(written);
  // stringify writes a half as an escape, which the encoder would let through. Encrypting text replaces
  // one in the same way, but tags are encrypted as JSON, so one in a tag is still there
  if (!/\\ud[89a-f]/.test(json)) return json;
  return JSON.stringify(written, (_, value: unknown) =>
    typeof value === 'string' ? value.replace(/\p{Surrogate}/gu, '\ufffd') : value
  );
}

/**
 * Write a body for sealing. Throws a RefusedBody for one that no client would read: sent, it would
 * lock its item out of sync on every other device. What reading only drops is no error.
 */
export function writeBody(body: Body): Uint8Array {
  const written = writeFields(FIELDS[body.type], body);
  if (body.type !== 'deletion') delete written.gone; // an unknown one would make it a deletion
  if (body.type === 'note' || body.type === 'version') {
    written.attachments = body.attachments.map(attachment => writeFields(ATTACHMENT, attachment));
  }

  let bytes: Uint8Array;
  try {
    bytes = new TextEncoder().encode(toJson(written));
  } catch {
    // What isn't JSON at all. The error of stringify may quote it
    throw new RefusedBody({ reason: 'unreadable' });
  }
  // With the reader itself, so that the two can't come to differ
  decode(body.type === 'deletion' ? 'note' : body.type, bytes);
  return bytes;
}
