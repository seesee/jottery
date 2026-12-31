// @vitest-environment node
/**
 * What an item of version 1 becomes when its account moves to sealed sync, shared with the other
 * clients through docs/sealed-convert-fixture.json. Any client can move an account, and each of the
 * others then reads what it wrote, so the bodies have to be the same to the byte.
 */
import fs from 'node:fs';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { ApplicationLockedError } from '../errors';
import { base64ToUint8Array } from '../utils/base64';
import { keyManager } from './keyManager';
import {
  convertDeletion, convertNote, convertSearch, convertVersion,
  type Converted, type OpenedDeletion, type OpenedNote, type OpenedSearch, type OpenedVersion,
} from './sealedConvert';
import { legacyDate, readBody, writeBody, type Body, type NoteBody } from './sealedBody';
import { deriveSyncKeys, legacyToken, revisionId, type SyncKeys } from './sealedFormat';
import { bodyOfNote, noteFrom } from './sealedItems';

type Case = { name: string; body?: string; cannotConvert?: string } & (
  | { kind: 'note'; item: OpenedNote }
  | { kind: 'version'; item: OpenedVersion }
  | { kind: 'search'; item: OpenedSearch }
  | { kind: 'deletion'; item: OpenedDeletion }
);

const fixture = JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../../docs/sealed-convert-fixture.json'), 'utf8')) as {
  description: string[];
  syncKey: string;
  cases: Case[];
  dates: Array<{ date: string; gives: string | null; token: string }>;
};

// Every field that an item can have. One that is missing here would go untested without a word
const CONTENTS = ['version', 'createdAt', 'content', 'tags', 'attachments', 'syntaxLanguage', 'wordWrap', 'showPreview', 'color', 'contentHash', 'parentHash'];
const FIELDS: Record<Case['kind'], string[]> = {
  note: [...CONTENTS, 'id', 'modifiedAt', 'pinned', 'archived', 'archivedAt', 'locked', 'lockedAt', 'deleted', 'deletedAt', 'hashChain'],
  version: [...CONTENTS, 'versionKey', 'noteId', 'syncedAt', 'reason'],
  search: ['id', 'name', 'query', 'order', 'createdAt', 'modifiedAt', 'deleted', 'deletedAt', 'version'],
  deletion: ['id', 'deletedAt'],
};
const FILE_FIELDS = ['id', 'filename', 'mimeType', 'size', 'data'];

let keys: SyncKeys;

beforeEach(async () => {
  const keyBytes = new Uint8Array(32).fill(7);
  const key = await crypto.subtle.importKey('raw', keyBytes, 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes, derivedAt: 1 });
  keys = await deriveSyncKeys(base64ToUint8Array(fixture.syncKey));
});

afterEach(() => keyManager.clearMasterKey());

function convert(given: Case): Promise<Converted<Body>> {
  switch (given.kind) {
    case 'note': return convertNote(given.item, keys);
    case 'version': return convertVersion(given.item, keys);
    case 'search': return convertSearch(given.item, keys);
    case 'deletion': return convertDeletion(given.item, keys);
  }
}

const textOf = (body: Body) => new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(writeBody(body));

const revOf = (body: Body, id: string) => {
  if (body.type === 'version') return revisionId(keys, 'note', body.noteId, body.contentHash);
  return revisionId(keys, body.type === 'search' ? 'search' : 'note', id, body.contentHash);
};

describe('sealed convert fixture', () => {
  it('has nothing that this file does not know', () => {
    expect(Object.keys(fixture)).toEqual(['description', 'syncKey', 'cases', 'dates']);
    for (const { name, kind, item, ...expected } of fixture.cases) {
      expect(Object.keys(expected), name).toEqual([expect.stringMatching(/^(body|cannotConvert)$/)]);
      expect(Object.keys(item).filter(field => !FIELDS[kind].includes(field)), name).toEqual([]);
      if ('attachments' in item) expect(item.attachments.flatMap(Object.keys).filter(field => !FILE_FIELDS.includes(field)), name).toEqual([]);
    }
    for (const date of fixture.dates) expect(Object.keys(date)).toEqual(['date', 'gives', 'token']);
  });

  it('has items of every kind that convert, and some that do not', () => {
    for (const kind of Object.keys(FIELDS)) {
      const ofKind = fixture.cases.filter(given => given.kind === kind);
      expect(ofKind.some(given => given.body), kind).toBe(true);
      expect(ofKind.some(given => given.cannotConvert), kind).toBe(true);
    }
  });

  it.each(fixture.cases)('$name', async given => {
    const converted = await convert(given);

    if (given.body === undefined) {
      expect(converted).toEqual({ ok: false, cannotConvert: given.cannotConvert });
    } else {
      expect(converted.ok ? textOf(converted.body) : converted).toBe(given.body);
    }
  });

  it.each(fixture.cases.filter(given => given.body !== undefined))('is read as the item it was: $name', async given => {
    const converted = await convert(given);
    if (!converted.ok) throw new Error(converted.cannotConvert);
    const id = given.kind === 'version' ? given.item.versionKey : given.item.id;
    const kind = given.kind === 'deletion' ? 'note' : given.kind;

    const read = await readBody({ kind, id, rev: await revOf(converted.body, id) }, writeBody(converted.body), keys);

    expect(read).toMatchObject({ ok: true, body: { type: given.kind } });
  });

  it.each(fixture.dates)('a date written as "$date"', async ({ date, gives, token }) => {
    const { contentHash: _, parentHash: __, hashChain: ___, ...item } = fixture.cases[0].item as OpenedNote;

    const converted = await convertNote({ ...item, modifiedAt: date }, keys) as { ok: true; body: NoteBody };

    expect(converted.ok).toBe(true);
    expect(converted.body.contentHash).toBe(token);
    expect(converted.body.modifiedAt).toBe(gives ?? converted.body.createdAt);
    // A device that has such a note of its own makes the same one. From a line feed it can't make any
    if (!date.includes('\n')) expect(await legacyToken(keys, 'note', item.id, legacyDate(date))).toBe(token);
  });

  it.each(['+0000', '+0100', '-0530', 'z', ' Z'])('a note stored with "%s" gets the same token when it is sent', async zone => {
    const date = `2025-01-02 09:15:00${zone}`;
    const { contentHash: _, parentHash: __, hashChain: ___, ...item } = fixture.cases[0].item as OpenedNote;
    const converted = await convertNote({ ...item, modifiedAt: date }, keys) as { ok: true; body: NoteBody };

    const stored = await noteFrom({ ...converted.body, modifiedAt: date });
    const sent = await bodyOfNote({ ...stored, contentHash: undefined }, keys);

    expect(sent.contentHash).toBe(converted.body.contentHash);
    expect(Date.parse(sent.modifiedAt)).toBe(Date.parse(converted.body.modifiedAt));
  });

  it('is locked without the key, which is not the item\'s fault', async () => {
    keyManager.clearMasterKey();

    await expect(convert(fixture.cases[0])).rejects.toThrow(ApplicationLockedError);
  });
});
