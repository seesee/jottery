// @vitest-environment node
/**
 * The rules that sealed sync's clients share, run by the TUI and iOS too: what the body inside a
 * sealed item may be (docs/sealed-body-fixture.json), and what happens to a revision chain and to a
 * version that arrives (docs/sealed-chain-fixture.json). If two clients read a body differently,
 * one of them locks a note out of sync or writes over part of it.
 */
import fs from 'node:fs';
import path from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import { extendChain, placeOn, repairChain, resolveVersion } from '../lib/services/chain';
import type { ChainItem, Revision, VersionAction } from '../lib/services/chain';
import { MAX_HASH_CHAIN_LENGTH } from '../lib/services/crypto';
import { readBody, RefusedBody, writeBody } from '../lib/services/sealedBody';
import type { Body, BodyItem, BodyKind, BodyRefusal, JsonObject, JsonValue } from '../lib/services/sealedBody';
import { deriveSyncKeys, newToken, revisionId, type RevisionKind, type SyncKeys } from '../lib/services/sealedFormat';
import { base64ToUint8Array } from '../lib/utils/base64';

type Shape = { required: string[]; optional?: string[] };

const load = (name: string): JsonObject =>
  JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../docs', name), 'utf8'));

/** A field this file doesn't know would otherwise go untested without a word */
function expectShape(value: JsonValue, { required, optional = [] }: Shape, where: string) {
  const names = Object.keys(value as JsonObject);
  expect(names.filter(name => ![...required, ...optional].includes(name)), `unknown in ${where}`).toEqual([]);
  expect(required.filter(name => !names.includes(name)), `missing in ${where}`).toEqual([]);
}

/** As text with sorted names, which also shows a field called __proto__ */
const canonical = (value: unknown): string =>
  JSON.stringify(value, (_, inner: unknown) =>
    typeof inner === 'object' && inner !== null && !Array.isArray(inner)
      ? Object.fromEntries(Object.entries(inner).sort(([a], [b]) => (a < b ? -1 : 1)))
      : inner
  );

const without = (object: JsonObject, names: string[]): JsonObject =>
  Object.fromEntries(Object.entries(object).filter(([name]) => !names.includes(name)));

describe('sealed body fixture', () => {
  interface BodyCase {
    name: string;
    kind: BodyKind;
    id: string;
    noteId?: string;
    rev: string;
    body?: JsonObject;
    text?: string;
    chainLength?: number;
    nestedLists?: number;
  }
  interface ReadCase extends BodyCase {
    gives: JsonObject;
    extra?: string[];
    attachmentExtra?: string[];
  }
  interface RefusedCase extends Partial<BodyCase> {
    name: string;
    like: string;
    set?: JsonObject;
    remove?: string[];
    bytes?: string;
    revOf?: { kind: RevisionKind; id: string; token: string };
    reason: BodyRefusal['reason'];
    field?: string;
  }
  interface UnwritableCase extends Pick<BodyCase, 'name' | 'chainLength' | 'nestedLists'> {
    like: string;
    set?: JsonObject;
    reason: BodyRefusal['reason'];
    field?: string;
  }
  type Kind = Body['type'];

  const KINDS = ['note', 'version', 'search', 'deletion'] as const;
  /** A case of each kind with a value in every field */
  const FULL: Record<Kind, string> = {
    note: 'note: every field',
    version: 'version: every field, and an id from before UUIDs',
    search: 'search: every field',
    deletion: 'deletion of a note',
  };

  const fixture = load('sealed-body-fixture.json') as unknown as {
    syncKey: string;
    fields: Record<Kind | 'attachment', Record<string, { type: string; required: boolean; default?: JsonValue }>>;
    read: ReadCase[];
    refused: RefusedCase[];
    unwritable: UnwritableCase[];
  };

  let keys: SyncKeys;
  beforeAll(async () => {
    keys = await deriveSyncKeys(base64ToUint8Array(fixture.syncKey));
  });

  /** Puts in what is too long to write out in the fixture */
  function filledIn(body: JsonObject, { chainLength, nestedLists }: Partial<BodyCase>): JsonObject {
    const filled = { ...body };
    if (chainLength) {
      const made = Array.from({ length: chainLength - 1 }, (_, i) => String(i + 1).padStart(22, '0'));
      filled.hashChain = [body.contentHash, ...made];
    }
    if (nestedLists) {
      let nested: JsonValue = [];
      for (let depth = 1; depth < nestedLists; depth++) nested = [nested];
      filled.nested = nested;
    }
    return filled;
  }

  const encode = (value: string) => new TextEncoder().encode(value);
  const bodyOf = (item: BodyCase): JsonObject => item.body ?? JSON.parse(item.text!);
  const bytesOf = (item: BodyCase) => encode(item.text ?? JSON.stringify(filledIn(bodyOf(item), item)));
  // With the server's noteId, as a pulled item has it: readBody has to pass over it
  const itemOf = ({ kind, id, noteId, rev }: BodyCase) => ({ kind, id, noteId, rev });

  function caseCalled(name: string): ReadCase {
    const found = fixture.read.find(item => item.name === name);
    if (!found) throw new Error(`no case called ${name}`);
    return found;
  }

  const refusalOf = ({ reason, field }: { reason: string; field?: string }) =>
    field === undefined ? { reason } : { reason, field };

  /** What was read, as the fixture writes it */
  function flat({ type: _, extra, ...known }: Body): JsonObject {
    const attachments = 'attachments' in known
      ? { attachments: known.attachments.map(({ extra: more, ...attachment }) => ({ ...attachment, ...more })) }
      : {};
    return { ...known, ...attachments, ...extra } as JsonObject;
  }

  async function readCase(item: BodyCase): Promise<Body> {
    const result = await readBody(itemOf(item), bytesOf(item), keys);
    if (!result.ok) throw new Error(`refused: ${JSON.stringify(result.refusal)}`);
    return result.body;
  }

  it('has nothing in it that this test passes over', () => {
    expectShape(fixture as unknown as JsonObject, { required: ['description', 'syncKey', 'types', 'fields', 'read', 'refused', 'unwritable'] }, 'the fixture');
    expect(Object.keys(fixture.fields)).toEqual([...KINDS, 'attachment']);
    for (const [kind, fields] of Object.entries(fixture.fields)) {
      for (const [field, attributes] of Object.entries(fields)) {
        // A required field has nothing to stand in for it
        expectShape(attributes as unknown as JsonObject, { required: ['type', 'required'], optional: attributes.required ? [] : ['default'] }, `${kind}: ${field}`);
      }
    }
    for (const item of fixture.read) {
      expectShape(item as unknown as JsonObject, {
        required: ['name', 'kind', 'id', 'rev', item.text === undefined ? 'body' : 'text', 'gives'],
        optional: ['noteId', 'extra', 'attachmentExtra', 'chainLength', 'nestedLists'],
      }, item.name);
    }
    for (const item of fixture.refused) {
      expectShape(item as unknown as JsonObject, {
        required: ['name', 'like', 'reason'],
        optional: ['id', 'noteId', 'rev', 'revOf', 'set', 'remove', 'text', 'bytes', 'chainLength', 'nestedLists', 'field'],
      }, item.name);
      if (item.revOf) expectShape(item.revOf, { required: ['kind', 'id', 'token'] }, `${item.name}, revOf`);
    }
    for (const item of fixture.unwritable) {
      expectShape(item as unknown as JsonObject, {
        required: ['name', 'like', 'reason'],
        optional: ['set', 'chainLength', 'nestedLists', 'field'],
      }, item.name);
    }
  });

  describe.each(KINDS)('the table of fields: %s', kind => {
    const item = caseCalled(FULL[kind]);
    const fields = Object.entries(fixture.fields[kind]).filter(([field]) => field !== 'gone'); // without it, it is no deletion
    const readWith = (body: JsonObject) => readBody(itemOf(item), encode(JSON.stringify(body)), keys);

    it.each(fields)('%s, missing or null', async (field, { type, required, default: standIn }) => {
      const body = bodyOf(item);
      expect(body).toHaveProperty(field);
      for (const changed of [without(body, [field]), { ...body, [field]: null }]) {
        const result = await readWith(changed);
        if (required) {
          expect(result).toEqual({ ok: false, refusal: { reason: 'field', field } });
        } else {
          // A date's default is the name of another date
          const expected = type === 'date' && typeof standIn === 'string' ? body[standIn] : standIn;
          expect(result.ok && flat(result.body)[field]).toEqual(expected);
        }
      }
    });
  });

  it.each(Object.entries(fixture.fields.attachment))('the table of fields: attachment, %s, missing or null', async (field, { required, default: standIn }) => {
    const item = caseCalled(FULL.note);
    const [attachment] = bodyOf(item).attachments as JsonObject[];
    expect(attachment).toHaveProperty(field);
    for (const changed of [without(attachment, [field]), { ...attachment, [field]: null }]) {
      const result = await readBody(itemOf(item), encode(JSON.stringify({ ...bodyOf(item), attachments: [changed] })), keys);
      if (required) {
        expect(result).toEqual({ ok: false, refusal: { reason: 'field', field: 'attachments' } });
      } else {
        expect(result.ok && (flat(result.body).attachments as JsonObject[])[0][field]).toEqual(standIn);
      }
    }
  });

  it('refuses every required field when it is missing, null or of the wrong type', () => {
    const names = new Set(fixture.refused.map(item => item.name));
    const missing = KINDS.flatMap(kind =>
      Object.entries(fixture.fields[kind])
        .filter(([field, { required }]) => required && field !== 'gone') // without it, it is no deletion
        .flatMap(([field]) => [`${kind}: no ${field}`, `${kind}: ${field} is null`, `${kind}: ${field} of the wrong type`])
    );

    expect(missing.filter(name => !names.has(name))).toEqual([]);
  });

  it('reads and writes back something of every kind', async () => {
    const types = await Promise.all(fixture.read.map(async item => (await readCase(item)).type));

    expect(new Set(types)).toEqual(new Set<Kind>(['note', 'version', 'search', 'deletion']));
  });

  describe.each(fixture.read)('$name', item => {
    const gives = filledIn(item.gives, item);

    it('has the rev its body gives', async () => {
      const { noteId, contentHash } = bodyOf(item) as { noteId: string; contentHash: string };
      const rev = item.kind === 'version'
        ? await revisionId(keys, 'note', noteId, contentHash)
        : await revisionId(keys, item.kind, item.id, contentHash);

      expect(item.rev).toBe(rev);
    });

    it('is read as the fixture says', async () => {
      const body = await readCase(item);
      const attachments = 'attachments' in body ? body.attachments : [];

      expect(body.type).toBe('gone' in gives ? 'deletion' : item.kind);
      expect(Object.keys(body.extra).sort()).toEqual([...(item.extra ?? [])].sort());
      const unknown = attachments.flatMap(attachment => Object.keys(attachment.extra));
      expect([...new Set(unknown)].sort()).toEqual([...(item.attachmentExtra ?? [])].sort());
      expect(canonical(flat(body))).toBe(canonical(gives));
    });

    it('is written back whole, and read the same again', async () => {
      const body = await readCase(item);
      const written = writeBody(body);

      expect(canonical(JSON.parse(new TextDecoder().decode(written)))).toBe(canonical(gives));
      expect(await readBody(itemOf(item), written, keys)).toEqual({ ok: true, body });
    });

    it('is written without letting an unknown field pass for a known one', async () => {
      const body = await readCase(item);
      const known = [...Object.keys(fixture.fields[body.type]), 'gone'];
      body.extra = { ...body.extra, ...Object.fromEntries(known.map(name => [name, 'wrong'])) };
      if (body.type === 'note' || body.type === 'version') {
        for (const attachment of body.attachments) {
          for (const name of Object.keys(fixture.fields.attachment)) attachment.extra[name] = 'wrong';
        }
      }

      expect(canonical(JSON.parse(new TextDecoder().decode(writeBody(body))))).toBe(canonical(gives));
    });
  });

  it.each(fixture.refused)('refuses $name', async item => {
    const like = caseCalled(item.like);
    const { kind, id, noteId, rev } = { ...like, ...item };
    if (item.revOf) expect(rev).toBe(await revisionId(keys, item.revOf.kind, item.revOf.id, item.revOf.token));
    const changed = filledIn({ ...without(bodyOf(like), item.remove ?? []), ...item.set }, item);
    const bytes = item.bytes === undefined
      ? encode(item.text ?? JSON.stringify(changed))
      : base64ToUint8Array(item.bytes);

    expect(await readBody(itemOf({ name: item.name, kind, id, noteId, rev }), bytes, keys)).toEqual({ ok: false, refusal: refusalOf(item) });
  });

  /** What writing a body throws, or undefined if it gives bytes */
  function errorOfWriting(body: Body): unknown {
    try {
      writeBody(body);
    } catch (error) {
      return error;
    }
  }

  it.each(fixture.unwritable)('does not write $name', async item => {
    const body = await readCase(caseCalled(item.like));
    const set: JsonObject = { ...item.set };
    if (set.attachments) set.attachments = (set.attachments as JsonObject[]).map(attachment => ({ ...attachment, extra: {} }));
    const { hashChain, nested } = filledIn({ contentHash: (body as { contentHash: string }).contentHash }, item);
    const changed = {
      ...body,
      ...set,
      ...(hashChain && { hashChain }),
      extra: { ...body.extra, ...(nested && { nested }) },
    } as Body;

    const error = errorOfWriting(changed);

    expect(error).toBeInstanceOf(RefusedBody);
    expect((error as RefusedBody).refusal).toEqual(refusalOf(item));
    // The reason and the field, and never the value
    expect((error as RefusedBody).message).toBe(item.field === undefined ? 'unreadable' : `${item.field} is missing or not allowed`);
  });

  it('does not write what only this client can hold, and says no value', async () => {
    const note = await readCase(caseCalled(FULL.note));
    const search = await readCase(caseCalled(FULL.search));
    const looped: Record<string, unknown> = {};
    looped.secret = looped;
    const cases: Array<[Body, Partial<Record<string, unknown>>, BodyRefusal]> = [
      [note, { createdAt: '2025-01-01 14:30' }, { reason: 'field', field: 'createdAt' }],
      [note, { modifiedAt: '2025-01-01T14:30:00' }, { reason: 'field', field: 'modifiedAt' }],
      [note, { content: undefined }, { reason: 'field', field: 'content' }],
      [note, { version: NaN }, { reason: 'field', field: 'version' }],
      [note, { pinned: 'secret' }, { reason: 'field', field: 'pinned' }],
      [search, { order: 'secret' }, { reason: 'field', field: 'order' }],
      [search, { version: 1.5 }, { reason: 'field', field: 'version' }],
      [note, { extra: { 'secret\ud83d': 1 } }, { reason: 'unreadable' }],
      [note, { extra: looped }, { reason: 'unreadable' }],
    ];
    for (const [body, change, refusal] of cases) {
      const error = errorOfWriting({ ...body, ...change } as Body);
      expect(error).toBeInstanceOf(RefusedBody);
      expect((error as RefusedBody).refusal).toEqual(refusal);
      expect(String((error as RefusedBody).stack)).not.toContain('secret');
      expect((error as RefusedBody).cause).toBeUndefined();
    }
  });

  it('reads the bodies that sealed-item-fixture.json seals under the same keys', async () => {
    const { items } = load('sealed-item-fixture.json') as unknown as { items: Array<BodyItem & { body: string }> };

    const results = await Promise.all(items.map(({ body, ...item }) => readBody(item, encode(body), keys)));

    expect(results.map(result => result.ok)).toEqual(items.map(() => true));
  });

  it('writes no half of a surrogate pair, which no client would read back', async () => {
    const item = fixture.read[0];
    const body = await readCase(item);
    if (body.type !== 'note') throw new Error('not a note');

    const written = writeBody({ ...body, content: '\ud83d\udd8b \\ud83d', tags: ['a\ud83d', '\udd8b'], extra: { later: ['\ud83d'] } });

    expect(await readBody(itemOf(item), written, keys)).toMatchObject({
      ok: true,
      body: { content: '\ud83d\udd8b \\ud83d', tags: ['a\ufffd', '\ufffd'], extra: { later: ['\ufffd'] } },
    });
  });
});

describe('sealed chain fixture', () => {
  type Item = Required<ChainItem>;
  type Held = { id: string; contentHash: string | null } | null;

  const fixture = load('sealed-chain-fixture.json') as unknown as {
    repair: Array<{ name: string; item: Item; chain: string[] }>;
    extend: Array<{ name: string; item: Item; newToken: string; gives: Revision }>;
    placeOn: Array<{ name: string; item: Item; remoteChain: string[]; newToken: string; gives: Revision }>;
    versions: Array<{ name: string; held: Held; pulled: { id: string; contentHash: string }; action: VersionAction }>;
  };

  it('has nothing in it that this test passes over', () => {
    const revision = ['contentHash', 'parentHash', 'hashChain'];
    const shapes: Record<string, string[]> = {
      repair: ['name', 'item', 'chain'],
      extend: ['name', 'item', 'newToken', 'gives'],
      placeOn: ['name', 'item', 'remoteChain', 'newToken', 'gives'],
      versions: ['name', 'held', 'pulled', 'action'],
      item: [...revision, 'acceptedToken'],
      gives: revision,
      held: ['id', 'contentHash'],
      pulled: ['id', 'contentHash'],
    };
    const { description: _, ...sections } = fixture as unknown as Record<string, JsonObject[]>;

    expect(Object.keys(sections)).toEqual(['repair', 'extend', 'placeOn', 'versions']);
    for (const [section, cases] of Object.entries(sections)) {
      for (const item of cases) {
        expectShape(item, { required: shapes[section] }, `${section}: ${item.name}`);
        for (const part of ['item', 'gives', 'held', 'pulled'].filter(name => item[name])) {
          expectShape(item[part], { required: shapes[part] }, `${section}: ${item.name}, ${part}`);
        }
      }
    }
  });

  it.each(fixture.repair)('repairs: $name', ({ item, chain }) => {
    expect(repairChain(item)).toEqual(chain);
  });

  it.each(fixture.repair)('leaves a repaired chain alone: $name', ({ item, chain }) => {
    expect(repairChain({ ...item, hashChain: chain })).toEqual(chain);
  });

  it.each(fixture.extend)('extends: $name', ({ item, newToken: token, gives }) => {
    expect(extendChain(item, token)).toEqual(gives);
  });

  it.each(fixture.placeOn)("places on the server's chain: $name", ({ item, remoteChain, newToken: token, gives }) => {
    expect(placeOn(item, remoteChain, token)).toEqual(gives);
  });

  it('never lets go of the accepted token, however long the chain grows', () => {
    let item: ChainItem = { contentHash: 'accepted', hashChain: ['accepted'], acceptedToken: 'accepted' };
    for (let i = 0; i < 3 * MAX_HASH_CHAIN_LENGTH; i++) item = { ...extendChain(item, newToken()), acceptedToken: 'accepted' };

    expect(item.hashChain).toHaveLength(MAX_HASH_CHAIN_LENGTH);
    expect(item.hashChain?.at(-1)).toBe('accepted');
  });

  it.each(fixture.versions)('a pulled version, $name: $action', ({ held, pulled, action }) => {
    expect(resolveVersion(held, pulled)).toBe(action);
  });

  it('expects everything that can become of a version', () => {
    const all: Record<VersionAction, true> = { store: true, ignore: true, storeAndRename: true };

    expect(new Set(fixture.versions.map(item => item.action))).toEqual(new Set(Object.keys(all)));
  });
});
