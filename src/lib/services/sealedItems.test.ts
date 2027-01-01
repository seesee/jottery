// @vitest-environment node
/**
 * Between what this client stores and what a sealed item holds, both ways. A field that is lost
 * or altered here is lost on every device, as the next push writes it over the server's copy.
 */
import fs from 'node:fs';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Attachment, DeletionRecord, Note, NoteVersion, SavedSearch, SealedItem } from '../types';
import { base64ToUint8Array } from '../utils/base64';
import { ApplicationLockedError } from '../errors';
import { cryptoService, decryptExtra, encryptExtra, encryptStringArray } from './crypto';
import { keyManager } from './keyManager';
import { readBody, type Body, type BodyKind, type JsonObject } from './sealedBody';
import { deriveSyncKeys, legacyToken, openItem, revisionId, SealedDataError, sealItem, type SyncKeys } from './sealedFormat';
import {
  bodyOfDeletion, bodyOfNote, bodyOfSearch, bodyOfVersion, deletionFrom, fileFrom, isKnownKind, noteFrom, openSealed, sealBody,
  sealDeletion, sealFile, searchFrom, UnwritableItem, versionFrom,
} from './sealedItems';

const load = (name: string) => JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../../docs', name), 'utf8'));
interface BodyCase { name: string; kind: BodyKind; id: string; rev: string; body?: JsonObject; text?: string; gives: JsonObject; chainLength?: number }
const bodies = load('sealed-body-fixture.json') as { syncKey: string; read: BodyCase[]; fields: Record<string, Record<string, unknown>> };
const format = load('sealed-item-fixture.json') as {
  syncKey: string;
  items: Array<{ name: string; kind: BodyKind; id: string; rev: string; body: string; sealed: string }>;
  blobs: Array<{ name: string; id: string; nonce: string; bytes: string; sealed: string }>;
};

const NOTE_ID = '3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34';
const FILE_ID = '9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d';
const TOKEN = 'Z2uLuEznJn3VIN7KSBHI8Q';
const PARENT = 'BICpPS6bCUuJ4I4Bl2CJrA';
const HEX_HASH = '8721d664ef60096aa559e1aa6c72caf1facf5ce08b03aa6921ed9af5645d5466';
const SHA_HASH = 'bz40m2Ceozv2b8dif7rGUgPyDHh6msTfZEZOiYO/00A=';

let key: CryptoKey;
let keys: SyncKeys;

beforeEach(async () => {
  key = await crypto.subtle.importKey('raw', new Uint8Array(32).fill(7), 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32).fill(7), derivedAt: 1 });
  keys = await deriveSyncKeys(base64ToUint8Array(bodies.syncKey));
});

afterEach(() => keyManager.clearMasterKey());

/** A client compares and stores them as text, and another can write them in any order */
it('reads and stores fields it doesn\'t know sorted by name, at every depth', async () => {
  const written = { later: [{ zeta: 1, alpha: { b: 2, a: [{ d: 4, c: 3 }] } }], early: 0 };
  const sorted = '{"early":0,"later":[{"alpha":{"a":[{"c":3,"d":4}],"b":2},"zeta":1}]}';
  const like = bodies.read.find(({ name }) => name === 'note: every field')!;
  const [attachment] = like.body!.attachments as JsonObject[];
  const text = JSON.stringify({ zeta: 1, ...like.body, attachments: [{ ...written, ...attachment }], alpha: written });

  const read = await readBody(like, new TextEncoder().encode(text), keys);

  if (!read.ok || read.body.type !== 'note') throw new Error('not read');
  expect(JSON.stringify(read.body.extra)).toMatch(`"alpha":${sorted},`);
  expect(Object.keys(read.body.extra)).toEqual(Object.keys(read.body.extra).sort());
  expect(JSON.stringify(read.body.attachments[0].extra)).toBe(sorted);
  const { extra, attachments } = await noteFrom(read.body);
  expect(JSON.stringify(await decryptExtra(extra, key))).toBe(JSON.stringify(read.body.extra));
  expect(JSON.stringify(await decryptExtra(attachments[0].extra, key))).toBe(sorted);
});

const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, key));
const encryptTags = async (tags: string[]) => [JSON.stringify(await encryptStringArray(tags, key))];
/** As it was encrypted: decryptText drops a byte order mark */
async function decrypt(stored: string): Promise<string> {
  const bytes = await cryptoService.decryptBinary(JSON.parse(stored), key);
  return new TextDecoder('utf-8', { ignoreBOM: true }).decode(bytes);
}

/** A stored item with its ciphertexts opened, as encrypting twice gives two texts */
async function plain(stored: Note | NoteVersion | SavedSearch): Promise<Record<string, unknown>> {
  const { extra, ...rest } = stored;
  const opened: Record<string, unknown> = { ...rest, extra: await decryptExtra(extra, key) };
  for (const field of ['content', 'name', 'query']) {
    if (typeof opened[field] === 'string') opened[field] = await decrypt(opened[field] as string);
  }
  if ('tags' in stored) opened.tags = (await Promise.all(stored.tags.map(async tag => JSON.parse(await decrypt(tag))))).flat();
  if ('attachments' in stored) {
    opened.attachments = await Promise.all(stored.attachments.map(async ({ extra: more, ...attachment }) => ({
      ...attachment, filename: await decrypt(attachment.filename), extra: await decryptExtra(more, key),
    })));
  }
  return opened;
}

const file = async (over: Partial<Attachment> = {}): Promise<Attachment> => ({
  id: FILE_ID, filename: await encrypt('résumé.txt'), mimeType: 'text/plain', size: 256, data: FILE_ID, ...over,
});

const fullNote = async (over: Partial<Note> = {}): Promise<Note> => ({
  id: NOTE_ID,
  createdAt: '2025-01-01T14:30:00.000Z',
  modifiedAt: '2025-01-02T09:15:00.000Z',
  content: await encrypt('# Title\nSome text'),
  tags: await encryptTags(['Work', 'café']),
  attachments: [await file({ extra: await encryptExtra({ alt: 'a photo' }, key) })],
  pinned: true,
  archived: true,
  archivedAt: '2025-01-02T09:00:00.000Z',
  locked: true,
  lockedAt: '2025-01-02T09:05:00.000Z',
  deleted: true,
  deletedAt: '2025-01-02T09:10:00.000Z',
  version: 6,
  wordWrap: false,
  syntaxLanguage: 'markdown',
  showPreview: true,
  color: 'blue',
  contentHash: TOKEN,
  parentHash: PARENT,
  hashChain: [TOKEN, PARENT, HEX_HASH],
  extra: await encryptExtra({ mood: { is: ['good', null, 1.5] } }, key),
  ...over,
});

/** What an old vault can hold: nothing that isn't required */
const bareNote = async (over: Partial<Note> = {}): Promise<Note> => ({
  id: NOTE_ID, createdAt: '2025-01-01T14:30:00.000Z', modifiedAt: '2025-01-02T09:15:00.000Z', content: await encrypt(''), tags: [],
  attachments: [], pinned: false, archived: false, locked: false, deleted: false, version: 0, ...over,
});

const fullVersion = async (over: Partial<NoteVersion> = {}): Promise<NoteVersion> => ({
  versionKey: `${NOTE_ID}:5`, noteId: NOTE_ID, version: 5, createdAt: '2025-01-01T18:00:00.000Z', syncedAt: '2025-01-01T18:00:05.000Z',
  content: await encrypt('as it was'), tags: await encryptTags(['Work']), attachments: [await file()], syntaxLanguage: 'python',
  wordWrap: true, showPreview: true, color: 'red', reason: 'manual-sync', contentHash: PARENT, parentHash: HEX_HASH,
  extra: await encryptExtra({ mood: 'good' }, key), ...over,
});

const fullSearch = async (over: Partial<SavedSearch> = {}): Promise<SavedSearch> => ({
  id: '7c9e6679-7425-40de-944b-e07fc1f90ae7', name: await encrypt('Café notes'), query: await encrypt('#work "café"'), order: 3,
  createdAt: '2025-01-03T10:00:00.000Z', modifiedAt: '2025-01-04T11:00:00.000Z', deleted: true, deletedAt: '2025-01-04T10:00:00.000Z',
  version: 2, contentHash: TOKEN, parentHash: PARENT, hashChain: [TOKEN, PARENT], extra: await encryptExtra({ icon: 'star' }, key), ...over,
});

/** What the other clients read, after it went over the wire */
async function received(item: SealedItem): Promise<Body> {
  const opened = await openSealed(item as SealedItem & { kind: BodyKind }, keys);
  if (!opened.ok) throw new Error(`refused: ${JSON.stringify(opened.refusal)}`);
  return opened.body;
}

/** What is thrown, for a promise that has to fail */
async function failure(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(() => { throw new Error('did not fail'); }, (error: unknown) => error);
}

const sealNote = async (note: Note) => sealBody(await bodyOfNote(note, keys), keys);
const sealVersion = async (version: NoteVersion) => sealBody(await bodyOfVersion(version, keys), keys);
const sealSearch = async (search: SavedSearch) => sealBody(await bodyOfSearch(search, keys), keys);

describe('a note', () => {
  it('has every field in its body that the fixture lists, but for showPreview and an attachment\'s data', async () => {
    const note = await fullNote();
    const body = await bodyOfNote(note, keys);

    expect(body).toEqual({
      type: 'note', id: NOTE_ID, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: '# Title\nSome text', tags: ['Work', 'café'],
      attachments: [{ id: FILE_ID, filename: 'résumé.txt', mimeType: 'text/plain', size: 256, extra: { alt: 'a photo' } }],
      pinned: true, archived: true, archivedAt: note.archivedAt, locked: true, lockedAt: note.lockedAt, deleted: true, deletedAt: note.deletedAt,
      version: 6, wordWrap: false, syntaxLanguage: 'markdown', color: 'blue', contentHash: TOKEN, parentHash: PARENT,
      hashChain: [TOKEN, PARENT, HEX_HASH], extra: { mood: { is: ['good', null, 1.5] } },
    });
    expect(Object.keys(body).filter(field => field !== 'type' && field !== 'extra').sort()).toEqual(Object.keys(bodies.fields.note).sort());
    const item = await sealNote(note);
    const written = JSON.parse(await openItem(keys, item, item.data));
    expect(Object.keys(written).sort()).toEqual([...Object.keys(bodies.fields.note), 'mood'].sort());
    expect(Object.keys(written.attachments[0]).sort()).toEqual(['alt', 'filename', 'id', 'mimeType', 'size']);
  });

  it.each<[string, () => Promise<Note>]>([
    ['with everything', fullNote],
    ['with nothing that isn\'t required', () => bareNote({ contentHash: TOKEN, hashChain: [TOKEN], parentHash: null })],
    ['with ids in upper case, as iOS writes them', async () => fullNote({
      id: NOTE_ID.toUpperCase(), attachments: [await file({ id: FILE_ID.toUpperCase(), data: FILE_ID.toUpperCase() })],
    })],
    ['with hashes from before tokens', () => fullNote({ contentHash: SHA_HASH, parentHash: HEX_HASH, hashChain: [SHA_HASH, HEX_HASH] })],
    ['with a language and a colour nobody has heard of', () => fullNote({ syntaxLanguage: 'c++-23', color: 'Mauve_2' })],
    ['with dates as the TUI writes them', () => fullNote({
      createdAt: '2025-01-01T14:30:00.123456789+00:00', modifiedAt: '2025-01-02T09:15:00+05:30', archivedAt: '2025-01-02T09:00:00Z',
    })],
    ['with text that is easily altered', async () => fullNote({
      content: await encrypt('\ufeffe\u0301 \u00e9\0\r\n\ud83d\udd8b\u2028'), tags: await encryptTags(['', ' a ', 'e\u0301', '\u00e9', 'A', 'a']),
    })],
    ['with a chain of 50', () => {
      const chain = [TOKEN, ...Array.from({ length: 49 }, (_, index) => String(index).padStart(22, '0'))];
      return fullNote({ parentHash: chain[1], hashChain: chain });
    }],
  ])('%s is the same after a round trip', async (_name, make) => {
    const note = await make();
    const body = await received(await sealNote(note));
    if (body.type !== 'note') throw new Error('not a note');

    const back = await noteFrom(body, note);

    // Undefined and absent are the same in what is stored
    expect(await plain(back)).toEqual(await plain({ ...note, showPreview: note.showPreview ?? false }));
  });

  it('keeps what only this device has, and nothing else from the one held', async () => {
    const held = await fullNote({
      showPreview: true, binnedAt: '2026-01-01T00:00:00.000Z', serverHash: PARENT, needsSync: true, syncedAt: '2025-01-01T00:00:00.000Z',
      onlyBinned: true, lackedToken: TOKEN, deletionHeld: true, attachments: [await file({ thumbnailData: FILE_ID, data: 'a0000000-0000-4000-8000-000000000001' })],
    });
    const body = await bodyOfNote(await bareNote({ contentHash: TOKEN, attachments: [await file()] }), keys);

    const taken = await noteFrom(body, held);

    expect(taken.showPreview).toBe(true);
    // Where its file and its thumbnail are on this device
    expect(taken.attachments).toMatchObject([{ id: FILE_ID, data: 'a0000000-0000-4000-8000-000000000001', thumbnailData: FILE_ID }]);
    for (const field of [
      'archivedAt', 'lockedAt', 'deletedAt', 'binnedAt', 'wordWrap', 'syntaxLanguage', 'color', 'extra',
      // Whether it is sent is for whoever stores it to say
      'serverHash', 'needsSync', 'syncedAt', 'onlyBinned', 'lackedToken', 'deletionHeld',
    ] as const) {
      expect(taken[field], field).toBeUndefined();
    }
  });

  it('is shown without its preview if this device has none of it', async () => {
    const taken = await noteFrom(await bodyOfNote(await fullNote(), keys));
    expect(taken.showPreview).toBe(false);
    expect(taken.attachments[0].data).toBe(FILE_ID);
    expect(taken.attachments[0]).not.toHaveProperty('thumbnailData');
  });

  it('goes on with its 30 days in the bin only if it was put there at the same time', async () => {
    const held = await fullNote({ binnedAt: '2026-01-01T00:00:00.000Z' });
    const body = await bodyOfNote(await fullNote(), keys);

    expect((await noteFrom(body, held)).binnedAt).toBe('2026-01-01T00:00:00.000Z');
    expect((await noteFrom({ ...body, deletedAt: '2025-01-02T10:10:00.000+01:00' }, held)).binnedAt).toBe('2026-01-01T00:00:00.000Z');
    expect((await noteFrom({ ...body, deletedAt: '2025-06-02T09:10:00.000Z' }, held)).binnedAt).toBeUndefined();
    expect((await noteFrom({ ...body, deleted: false }, held)).binnedAt).toBeUndefined();
  });

  it('is stored encrypted under the local key', async () => {
    const taken = await noteFrom(await bodyOfNote(await fullNote(), keys));
    const { id: _id, contentHash: _hash, parentHash: _parent, hashChain: _chain, ...rest } = taken;
    expect(JSON.stringify(rest)).not.toMatch(/Title|Some text|Work|caf|sum|photo|mood|good/);
  });

  it('stores no more than 50 of a longer chain', async () => {
    const chain = Array.from({ length: 1000 }, (_, index) => String(index).padStart(22, '0'));
    const body = await bodyOfNote(await fullNote(), keys);
    const taken = await noteFrom({ ...body, contentHash: chain[0], parentHash: chain[1], hashChain: chain });
    expect(taken.hashChain).toEqual(chain.slice(0, 50));
  });

  it('reads tags that an older client encrypted each by itself', async () => {
    const tags = await Promise.all(['Work', 'café'].map(async tag => encrypt(JSON.stringify(tag))));
    expect((await bodyOfNote(await fullNote({ tags }), keys)).tags).toEqual(['Work', 'café']);
  });

  it('leaves out what is no tag, as this client never showed it', async () => {
    const tags = [await encrypt(JSON.stringify(['Work', 5, null]))];
    expect((await bodyOfNote(await fullNote({ tags }), keys)).tags).toEqual(['Work']);
  });

  it('gets the token every device makes for it if it has no hash, and a chain of that', async () => {
    const legacy = await legacyToken(keys, 'note', NOTE_ID, '2025-01-02T09:15:00.000Z');
    for (const contentHash of [undefined, '']) {
      const item = await sealNote(await bareNote({ contentHash }));
      expect(await received(item)).toMatchObject({ contentHash: legacy, hashChain: [legacy] });
      expect(item.rev).toBe(await revisionId(keys, 'note', NOTE_ID, legacy));
    }
  });

  it('has a chain with all it was built on, though an edit from before joining dropped that', async () => {
    const note = await fullNote({ hashChain: [HEX_HASH], serverHash: SHA_HASH, needsSync: true });
    expect((await bodyOfNote(note, keys)).hashChain).toEqual([TOKEN, SHA_HASH, PARENT, HEX_HASH]);
  });

  describe('that an import or a backup left unchecked', () => {
    const anyDate = (value: unknown) => value as string;

    it.each<[string, unknown, string]>([
      ['without a timezone', '2025-01-01T14:30:00', '14:30:00.000'],
      ['without a timezone, with decimals', '2025-01-01T14:30:00.1239', '14:30:00.123'],
      ['without a timezone or seconds', '2025-01-01T14:30', '14:30:00.000'],
      ['with a space', '2025-01-01 14:30', '14:30:00.000'],
      ['with a space and an offset', '2025-01-01 14:30:00+01:00', '13:30:00.000'],
      ['of a day', '2025-01-01', '00:00:00.000'],
      ['in small letters', '2025-01-01t14:30:00z', '14:30:00.000'],
      ['with ten decimals', '2025-01-01T14:30:00.1234567891Z', '14:30:00.123'],
      ['in words', 'Wed, 01 Jan 2025 14:30:00 GMT', '14:30:00.000'],
      ['in words without a timezone', 'Jan 1, 2025 14:30:00', '14:30:00.000'],
      ['in words of a day', 'Jan 1, 2025', '00:00:00.000'],
      ['as JavaScript prints it', 'Wed Jan 01 2025 14:30:00 GMT+0530 (India Standard Time)', '09:00:00.000'],
      ['with the name of a timezone', 'Jan 1, 2025 14:30:00 EST', '19:30:00.000'],
      ['in milliseconds', 1735741800000, '14:30:00.000'],
    ])('gets a date %s written as one that every client reads, wherever this device is', async (_name, value, time) => {
      const dates = { createdAt: anyDate(value), modifiedAt: anyDate(value), archivedAt: anyDate(value), lockedAt: anyDate(value), deletedAt: anyDate(value) };
      const home = process.env.TZ;
      try {
        for (const zone of ['UTC', 'America/New_York', 'Asia/Kolkata']) {
          process.env.TZ = zone;
          expect(new Date('2025-01-01T00:00:00').toISOString() === '2025-01-01T00:00:00.000Z').toBe(zone === 'UTC');
          const body = await received(await sealNote(await fullNote(dates))) as unknown as Record<string, string>;
          for (const field of Object.keys(dates)) expect(body[field], `${field} in ${zone}`).toBe(`2025-01-01T${time}Z`);
        }
      } finally {
        if (home === undefined) delete process.env.TZ;
        else process.env.TZ = home;
      }
    });

    it.each<[string, Partial<Record<keyof Note, unknown>>]>([
      ['modifiedAt', { createdAt: 'secret', modifiedAt: 'secret' }],
      ['modifiedAt', { modifiedAt: undefined }],
      ['modifiedAt', { modifiedAt: '+010000-01-01T00:00:00.000Z' }],
      ['deletedAt', { deletedAt: 'secret' }],
      ['content', { content: 'secret' }],
      ['content', { content: undefined }],
      ['tags', { tags: ['secret'] }],
      ['extra', { extra: 'secret' }],
      ['contentHash', { contentHash: 'secret' }],
      ['id', { id: 'secret' }],
      ['wordWrap', { wordWrap: 'secret' }],
      ['syntaxLanguage', { syntaxLanguage: { secret: 1 } }],
      ['attachments', { attachments: [{ id: 'secret', filename: 'secret', mimeType: 'secret', size: 1, data: 'secret' }] }],
      ['attachments', { attachments: [{ id: FILE_ID, filename: 'secret', mimeType: 'secret', size: 1, data: 'secret' }] }],
    ])('says that %s can\'t be written, and never what is there', async (field, wrong) => {
      const error = await failure(sealNote(await fullNote(wrong as Partial<Note>)));

      expect(error).toBeInstanceOf(UnwritableItem);
      expect(error).toMatchObject({ kind: 'note', id: field === 'id' ? 'secret' : NOTE_ID, field });
      expect((error as Error).cause).toBeUndefined();
      const { message, stack = '' } = error as Error;
      if (field !== 'id') expect(`${message} ${stack.split('\n    at ')[0]}`).not.toContain('secret');
    });

    it.each([undefined, null, '', 'secret', '2025-02-30T10:00:00Z', '+010000-01-01T00:00:00.000Z'])(
      'is sent with its modifiedAt if its createdAt, %j, can\'t be read, as no edit could mend that', async createdAt => {
        const note = await fullNote({ createdAt: createdAt as string, modifiedAt: '2025-01-02 09:15:00Z' });
        expect(await received(await sealNote(note))).toMatchObject({ createdAt: '2025-01-02T09:15:00.000Z', modifiedAt: '2025-01-02T09:15:00.000Z' });
      });

    // Date.parse makes the first or the second of March of these, and the next day of 24 o'clock
    it.each(['2025-02-30T10:00:00Z', '2025-02-29T10:00:00.000Z', '2025-04-31T10:00:00+01:00', '2025-02-30T10:00:00', '2025-02-30 10:00Z', '2025-02-30',
      '2025-01-01T24:00:00Z', '2025-01-01T24:00:00', '2025-01-01 24:00', '2025-01-01T24:00:00.000+01:00', 'Jan 1, 2025 24:00:00 GMT'])(
      'isn\'t moved to another day if the time it has, as in %s, doesn\'t exist', async date => {
        for (const field of ['modifiedAt', 'archivedAt', 'lockedAt', 'deletedAt']) {
          expect(await failure(sealNote(await fullNote({ [field]: date })))).toMatchObject({ field });
        }
        expect(await failure(sealVersion(await fullVersion({ createdAt: date })))).toMatchObject({ field: 'createdAt' });
        expect(await failure(sealSearch(await fullSearch({ createdAt: date })))).toMatchObject({ field: 'createdAt' });
      });

    it.each([
      [1.5, 2, 2], [-1, 0, 0], [-0.2, 0, 0], [2 ** 31, 2 ** 31 - 1, 2 ** 31], [2 ** 60, 2 ** 31 - 1, 2 ** 53 - 1],
      [Infinity, 2 ** 31 - 1, 2 ** 53 - 1], [NaN, 0, 0], ['3', 0, 0], [undefined, 0, 0], [null, 0, 0],
    ])('has the version and the size %j written as the nearest that a reader takes', async (stored, version, size) => {
      const attachments = [await file({ size: stored as number })];
      const body = await received(await sealNote(await fullNote({ version: stored as number, attachments })));
      expect(body).toMatchObject({ version, attachments: [{ size }] });
      expect(await received(await sealVersion(await fullVersion({ version: stored as number, attachments })))).toMatchObject({ version, attachments: [{ size }] });
      expect(await received(await sealSearch(await fullSearch({ version: stored as number })))).toMatchObject({ version });
    });

    it('says so of tags that were encrypted under another key, and doesn\'t send none', async () => {
      const other = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
      const tags = [JSON.stringify(await encryptStringArray(['a'], other)), ...await encryptTags(['b'])];
      expect(await failure(bodyOfNote(await fullNote({ tags }), keys))).toMatchObject({ field: 'tags' });
    });

    it('says so of fields that are nested too deep', async () => {
      let deep: JsonObject = {};
      for (let i = 0; i < 200; i++) deep = { deep };
      expect(await failure(sealNote(await fullNote({ extra: await encryptExtra(deep, key) })))).toMatchObject({ field: 'extra' });
    });
  });

  it('is not said to be unwritable because the app is locked', async () => {
    const note = await fullNote();
    const body = await bodyOfNote(note, keys);
    keyManager.clearMasterKey();
    await expect(bodyOfNote(note, keys)).rejects.toBeInstanceOf(ApplicationLockedError);
    await expect(noteFrom(body)).rejects.toBeInstanceOf(ApplicationLockedError);
  });
});

describe('a version', () => {
  it.each<[string, () => Promise<NoteVersion>]>([
    ['with everything, its colour too', fullVersion],
    ['with an id of its own', () => fullVersion({ versionKey: 'c56a4180-65aa-42ec-a945-5fd21dec0538' })],
    ['kept by iOS under a key for itself', () => fullVersion({ versionKey: `${NOTE_ID}:local:C56A4180-65AA-42EC-A945-5FD21DEC0538` })],
    ['with nothing that isn\'t required', async () => ({
      versionKey: `${NOTE_ID}:0`, noteId: NOTE_ID, version: 0, createdAt: '2025-01-01T18:00:00Z', syncedAt: '2025-01-01T18:00:00Z', content: await encrypt(''),
      tags: [], attachments: [], reason: 'sync', contentHash: TOKEN, parentHash: null,
    })],
  ])('%s is the same after a round trip', async (_name, make) => {
    const version = await make();
    const body = await received(await sealVersion(version));
    if (body.type !== 'version') throw new Error('not a version');

    expect(await plain(await versionFrom(body, version))).toEqual(await plain(version));
    expect(await plain(await versionFrom(body))).toEqual(await plain({ ...version, showPreview: undefined }));
  });

  it('has every field in its body that the fixture lists', async () => {
    const body = await bodyOfVersion(await fullVersion(), keys);
    expect(Object.keys(body).filter(field => field !== 'type' && field !== 'extra').sort()).toEqual(Object.keys(bodies.fields.version).sort());
    expect(body.color).toBe('red');
  });

  it('gets the token every device makes for it if it has no hash, from its date as today\'s sync sends it', async () => {
    const [known] = load('sealed-item-fixture.json').legacyTokens.filter(({ kind }: { kind: string }) => kind === 'version');
    const version = await fullVersion({ versionKey: known.id, createdAt: known.date, contentHash: undefined });
    expect((await bodyOfVersion(version, keys)).contentHash).toBe(known.token);

    const odd = await fullVersion({ createdAt: '2025-01-01 18:00Z', contentHash: undefined });
    const body = await bodyOfVersion(odd, keys);
    expect(body.contentHash).toBe(await legacyToken(keys, 'version', odd.versionKey, '2025-01-01 18:00Z'));
    expect(body.createdAt).toBe('2025-01-01T18:00:00.000Z');
  });

  it.each<[string, Partial<NoteVersion>]>([
    ['versionKey', { versionKey: 'a0000000-0000-4000-8000-000000000001:5' }],
    ['versionKey', { versionKey: `${NOTE_ID}:\n` }],
    ['versionKey', { versionKey: `${NOTE_ID}:\n`, contentHash: undefined }],
    ['noteId', { noteId: 'secret' }],
    ['createdAt', { createdAt: 'a\nb', contentHash: undefined }],
    ['tags', { tags: ['secret'] }],
  ])('says that %s can\'t be written', async (field, wrong) => {
    const version = await fullVersion(wrong);
    expect(await failure(sealVersion(version))).toMatchObject({ name: 'UnwritableItem', kind: 'version', id: version.versionKey, field });
  });
});

describe('a saved search', () => {
  it('is the same after a round trip', async () => {
    for (const search of [await fullSearch(), await fullSearch({ order: 0, deleted: false, deletedAt: undefined, extra: undefined, parentHash: null, hashChain: [TOKEN] })]) {
      const body = await received(await sealSearch(search));
      if (body.type !== 'search') throw new Error('not a search');
      expect(await plain(await searchFrom(body))).toEqual(await plain(search));
    }
  });

  it('has every field in its body that the fixture lists', async () => {
    const body = await bodyOfSearch(await fullSearch(), keys);
    expect(Object.keys(body).filter(field => field !== 'type' && field !== 'extra').sort()).toEqual(Object.keys(bodies.fields.search).sort());
  });

  it('gets the token every device makes for it if it has no hash, as none had before', async () => {
    const [known] = load('sealed-item-fixture.json').legacyTokens.filter(({ kind }: { kind: string }) => kind === 'search');
    const search = await fullSearch({ id: known.id, modifiedAt: known.date, contentHash: undefined, parentHash: undefined, hashChain: undefined });
    expect(await bodyOfSearch(search, keys)).toMatchObject({ contentHash: known.token, hashChain: [known.token] });
  });

  it.each([[1.5, 2], [2.4, 2], [-0.2, 0], [1e300, 0], [NaN, 0], [Infinity, 0], ['3', 0], [null, 0], [undefined, 0], [-7, -7]])(
    'with the order %s is sent with %s', async (order, sent) => {
      const body = await received(await sealSearch(await fullSearch({ order: order as number })));
      expect(body).toMatchObject({ order: sent });
      expect(Object.is((body as { order: number }).order, -0)).toBe(false);
    });

  it.each(['name', 'query'] as const)('that was left as plaintext is not sent: %s', async field => {
    expect(await failure(bodyOfSearch(await fullSearch({ [field]: 'secret' }), keys))).toMatchObject({ kind: 'search', field });
  });
});

describe('a deletion', () => {
  const record: DeletionRecord = {
    id: NOTE_ID, deletedAt: '2025-01-05T12:00:00.000Z', synced: false, kind: 'note', token: TOKEN, chain: [TOKEN, PARENT, HEX_HASH], acceptedToken: PARENT,
  };

  it.each(['note', 'search'] as const)('of a %s says no more than that', async kind => {
    const item = await sealDeletion({ ...record, kind }, keys);

    expect(item).toMatchObject({ kind, id: NOTE_ID, noteId: null, gone: true, blobs: [], rev: await revisionId(keys, kind, NOTE_ID, TOKEN) });
    expect(item.ancestors).toEqual(await Promise.all([PARENT, HEX_HASH].map(token => revisionId(keys, kind, NOTE_ID, token))));
    const body = await received(item);
    expect(body).toEqual({ type: 'deletion', gone: true, deletedAt: record.deletedAt, contentHash: TOKEN, hashChain: [TOKEN, PARENT, HEX_HASH], extra: {} });
    if (body.type !== 'deletion') throw new Error('not a deletion');
    expect(deletionFrom({ kind, id: NOTE_ID }, body)).toEqual({
      id: NOTE_ID, deletedAt: record.deletedAt, synced: true, kind, token: TOKEN, chain: [TOKEN, PARENT, HEX_HASH],
    });
  });

  it('from before tokens gets the one that every device makes', async () => {
    const old: DeletionRecord = { id: NOTE_ID, deletedAt: '2025-01-05T12:00:00.000Z', synced: false };
    const token = await legacyToken(keys, 'note', NOTE_ID, old.deletedAt);
    expect(await bodyOfDeletion(old, keys)).toMatchObject({ contentHash: token, hashChain: [token] });
  });

  it.each(['not-a-uuid', '', `${NOTE_ID}\n`, `a\nb`, ` ${NOTE_ID}`, NOTE_ID.replaceAll('-', '')])('of %j, which is no id, is not sent', async id => {
    // With a token and without, as the token is made from the id
    for (const token of [TOKEN, undefined]) {
      for (const kind of ['note', 'search'] as const) {
        const wrong = { ...record, kind, id, token };
        for (const attempt of [() => sealDeletion(wrong, keys), () => bodyOfDeletion(wrong, keys)]) {
          const error = await failure(attempt());
          expect(error).toBeInstanceOf(UnwritableItem);
          expect(error).toMatchObject({ kind, id, field: 'id' });
        }
      }
    }
  });

  it('of an id in upper case, as iOS writes them, is sent', async () => {
    const id = NOTE_ID.toUpperCase();
    const item = await sealDeletion({ ...record, id }, keys);
    expect(item).toMatchObject({ id, rev: await revisionId(keys, 'note', id, TOKEN) });
    expect(await received(item)).toMatchObject({ type: 'deletion' });
  });

  it('with a date that is none says so', async () => {
    expect(await failure(sealDeletion({ ...record, deletedAt: 'secret' }, keys))).toMatchObject({ kind: 'note', id: NOTE_ID, field: 'deletedAt' });
  });
});

describe('the token of an item without one', () => {
  const tokensOf = async (date: string) => [
    (await bodyOfNote(await fullNote({ modifiedAt: date, contentHash: undefined }), keys)).contentHash,
    (await bodyOfVersion(await fullVersion({ createdAt: date, contentHash: undefined }), keys)).contentHash,
    (await bodyOfSearch(await fullSearch({ modifiedAt: date, contentHash: undefined }), keys)).contentHash,
    (await bodyOfDeletion({ id: NOTE_ID, deletedAt: date, synced: false }, keys)).contentHash,
  ];
  const madeFrom = async (text: string) => [
    await legacyToken(keys, 'note', NOTE_ID, text), await legacyToken(keys, 'version', `${NOTE_ID}:5`, text),
    await legacyToken(keys, 'search', (await fullSearch()).id, text), await legacyToken(keys, 'note', NOTE_ID, text),
  ];

  it.each([
    '2025-01-02T09:15:00Z', '2025-01-02T09:15:00+00:00', '2025-01-02T14:45:00+05:30', '2025-01-02T09:15:00.000Z', '2025-01-02T09:15:00.000000Z',
    '2025-01-02T09:15:00.0Z', '2025-01-02T04:15:00.000000000-05:00',
  ])('is the same however the client that stored it wrote the time: %s', async date => {
    expect(await tokensOf(date)).toEqual(await madeFrom('2025-01-02T09:15:00.000Z'));
  });

  it.each([
    ['2025-01-02T09:15:00.123999Z', '2025-01-02T09:15:00.123Z'], ['2025-01-02T09:15:59.999999999+00:00', '2025-01-02T09:15:59.999Z'],
    ['2025-01-02T09:15:00.5Z', '2025-01-02T09:15:00.500Z'], ['1969-12-31T23:59:59.9996Z', '1969-12-31T23:59:59.999Z'],
  ])('is made from the time cut to milliseconds, not rounded: %s', async (date, text) => {
    expect(await tokensOf(date)).toEqual(await madeFrom(text));
  });

  it.each(['2025-01-02 09:15', '2025-02-30T10:00:00Z', 'no date'])('is made from the text of a date that not every client reads: %s', async date => {
    const note = { id: NOTE_ID, deletedAt: date, synced: false };
    // Read here in this device's timezone, or as another day, it would differ between devices
    const [expected] = await madeFrom(date);
    expect((await bodyOfDeletion(note, keys)).contentHash).toBe(expected);
  });
});

describe('what the server sees of an item', () => {
  it('is worked out from the body', async () => {
    const note = await fullNote();
    const item = await sealNote(note);

    expect(item).toEqual({
      kind: 'note', id: NOTE_ID, noteId: null, rev: await revisionId(keys, 'note', NOTE_ID, TOKEN),
      ancestors: [await revisionId(keys, 'note', NOTE_ID, PARENT), await revisionId(keys, 'note', NOTE_ID, HEX_HASH)],
      blobs: [FILE_ID], gone: false, data: expect.any(Uint8Array),
    });
    // In the bin isn't gone
    expect(note.deleted).toBe(true);
  });

  it('is of the note\'s state for a version, which has no chain', async () => {
    expect(await sealVersion(await fullVersion())).toMatchObject({
      kind: 'version', id: `${NOTE_ID}:5`, noteId: NOTE_ID, rev: await revisionId(keys, 'note', NOTE_ID, PARENT), ancestors: [], blobs: [FILE_ID], gone: false,
    });
  });

  it('is by the search\'s own kind', async () => {
    const search = await fullSearch();
    expect(await sealSearch(search)).toMatchObject({
      kind: 'search', noteId: null, rev: await revisionId(keys, 'search', search.id, TOKEN),
      ancestors: [await revisionId(keys, 'search', search.id, PARENT)], blobs: [],
    });
  });

  it('leaves out what is no token in a chain, as a reader does', async () => {
    const body = await bodyOfNote(await fullNote(), keys);
    const item = await sealBody({ ...body, hashChain: [TOKEN, 'short', 'with\na line feed in it', PARENT] }, keys);
    expect(item.ancestors).toEqual([await revisionId(keys, 'note', NOTE_ID, PARENT)]);
  });

  it('is sealed with a nonce of its own each time', async () => {
    const note = await fullNote();
    const [first, second] = [await sealNote(note), await sealNote(note)];
    expect(first.data.slice(1, 13)).not.toEqual(second.data.slice(1, 13));
  });
});

describe('the fixtures', () => {
  // The chain of 1,000 is cut when it is stored, as the fixture says
  it.each(bodies.read.filter(({ chainLength }) => !chainLength))('$name: taken, stored, and sent again', async ({ kind, id, rev, body, text, gives }) => {
    const bytes = new TextEncoder().encode(text ?? JSON.stringify(body));
    const read = await readBody({ kind, id, rev }, bytes, keys);
    if (!read.ok) throw new Error('refused');

    const item = await (async () => {
      switch (read.body.type) {
        case 'note': return sealNote(await noteFrom(read.body));
        case 'version': return sealVersion(await versionFrom(read.body));
        case 'search': return sealSearch(await searchFrom(read.body));
        case 'deletion': return sealDeletion(deletionFrom({ kind: kind as 'note' | 'search', id }, read.body), keys);
      }
    })();

    expect(item).toMatchObject({ kind, id, rev });
    const again = await received(item);
    // Nothing sends a deletion again that came from a server, so what it doesn't know of one isn't stored
    const expected = read.body.type === 'deletion' ? { ...read.body, extra: {} } : read.body;
    // Only which tokens a chain holds counts: repairing it takes the item's own out of the rest
    const chainOf = (value: Body) => 'hashChain' in value ? new Set(value.hashChain) : undefined;
    expect({ ...again, hashChain: chainOf(again) }).toEqual({ ...expected, hashChain: chainOf(expected) });
    expect(gives).toBeDefined();
  });

  it.each(format.items)('opens $name, as another client sealed it', async ({ kind, id, rev, sealed, body }) => {
    const item = { kind, id, rev, noteId: null, ancestors: [], blobs: [], gone: false, data: base64ToUint8Array(sealed) };
    expect(await openSealed(item, keys)).toEqual(await readBody({ kind, id, rev }, new TextEncoder().encode(body), keys));
  });
});

describe('an item from a server', () => {
  it('is passed over if it is of a later kind', async () => {
    const item = await sealNote(await fullNote());
    expect(['note', 'version', 'search', 'drawing', 'file', ''].filter(kind => isKnownKind({ ...item, kind }))).toEqual(['note', 'version', 'search']);
  });

  it.each<[string, (item: SealedItem, other: SealedItem) => Partial<SealedItem>, unknown]>([
    ['with another item\'s data', (_, other) => ({ data: other.data }), { reason: 'sealed' }],
    ['under another rev', (_, other) => ({ rev: other.rev }), { reason: 'sealed' }],
    ['with one bit changed', ({ data }) => ({ data: data.map((byte, index) => (index === 20 ? byte ^ 1 : byte)) }), { reason: 'sealed' }],
    ['cut short', ({ data }) => ({ data: data.slice(0, 20) }), { reason: 'sealed' }],
  ])('%s doesn\'t open', async (_name, change, refusal) => {
    const item = await sealNote(await fullNote());
    const other = await sealNote(await fullNote({ contentHash: PARENT, hashChain: [PARENT] }));
    expect(await openSealed({ ...item, kind: 'note', ...change(item, other) } as SealedItem & { kind: 'note' }, keys)).toEqual({ ok: false, refusal });
  });

  it('that opens but holds something else is refused as its body is', async () => {
    const name = { kind: 'note' as const, id: NOTE_ID, rev: await revisionId(keys, 'note', NOTE_ID, TOKEN) };
    const outside = { noteId: null, ancestors: [], blobs: [], gone: false };
    const data = await sealItem(keys, name, '{"id":5}');
    expect(await openSealed({ ...name, ...outside, data }, keys)).toEqual({ ok: false, refusal: { reason: 'field', field: 'id' } });
  });
});

describe('a file', () => {
  /** As attachmentService stores one */
  const store = async (bytes: Uint8Array) =>
    new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(bytes.slice().buffer, key))).buffer as ArrayBuffer;
  const contents = async (stored: ArrayBuffer) =>
    new Uint8Array(await cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(stored)), key));

  it.each(format.blobs)('is sealed as its raw bytes, and stored again as it was: $name', async ({ id, nonce, bytes, sealed }) => {
    const raw = base64ToUint8Array(bytes);
    const sent = await sealFile(id, await store(raw), keys, base64ToUint8Array(nonce));

    expect(sent).toEqual(base64ToUint8Array(sealed));
    expect(await contents(await fileFrom(id, sent, keys))).toEqual(raw);
  });

  it('of another id doesn\'t open, and nor does one that was altered', async () => {
    const sent = await sealFile(FILE_ID, await store(new Uint8Array([1, 2, 3])), keys);
    // Each is asked only as it is expected: one that fails before anybody listens ends the whole run
    for (const open of [() => fileFrom(NOTE_ID, sent, keys), () => fileFrom(FILE_ID, sent.map((byte, index) => index === 14 ? byte ^ 1 : byte), keys)]) {
      expect(await failure(open())).toBeInstanceOf(SealedDataError);
    }
  });

  it('that isn\'t readable here is not sent', async () => {
    const stored = new TextEncoder().encode('secret').buffer as ArrayBuffer;
    const error = await failure(sealFile(FILE_ID, stored, keys));
    expect(error).toMatchObject({ name: 'UnwritableItem', kind: 'file', id: FILE_ID, field: 'data' });
    expect(String(error)).not.toContain('secret');
  });
});
