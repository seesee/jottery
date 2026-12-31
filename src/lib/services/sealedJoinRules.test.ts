// @vitest-environment node
/**
 * The rules for joining a sealed account with notes from before, shared with the other clients
 * through docs/sealed-join-fixture.json. If two devices make another token for the same old note,
 * every note is in a conflict; and a wrong answer on an old deletion loses one.
 */
import fs from 'node:fs';
import path from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import { base64ToUint8Array } from '../utils/base64';
import type { Vault } from './sealedClient';
import { deriveSyncKeys, type SyncKeys } from './sealedFormat';
import {
  afterFullPull, prepareToJoin, settleOldDeletion, situation, tokenBeforeJoining,
  type DeviceState, type OldDeletion, type OldItem, type ServerItem, type Situation, type UnsentItem,
} from './sealedJoinRules';
import type { Revision } from './chain';

interface Item extends UnsentItem {
  onlyBinned: boolean;
  deletedElsewhere: boolean;
}

const fixture = JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../../docs/sealed-join-fixture.json'), 'utf8')) as {
  description: string[];
  syncKey: string;
  newToken: string;
  tokens: Array<{ name: string; item: OldItem; token: string | null }>;
  items: Array<{ name: string; item: Item; prepared: Revision | null; notBrought: 'upload' | 'leave' }>;
  deletions: Array<{ name: string; deletion: OldDeletion; server: ServerItem; outcome: 'send' | 'drop'; chain?: string[] }>;
  situations: Array<{ name: string; vault: Vault | null; device: DeviceState; situation: Situation }>;
};

// A record, so that a new one doesn't type-check until it is listed here
const SITUATIONS: Record<Situation, true> = {
  oldServer: true, lowerGeneration: true, committed: true, current: true,
  needsKey: true, needsUpgrade: true, serverEmpty: true, newAccount: true,
};

/** A field this file doesn't know would otherwise go untested without a word */
const expectFields = (value: object, fields: string[], where: string) => expect(Object.keys(value).sort(), where).toEqual([...fields].sort());

let keys: SyncKeys;
beforeAll(async () => {
  keys = await deriveSyncKeys(base64ToUint8Array(fixture.syncKey));
});

describe('sealed join fixture', () => {
  it('has nothing that this file does not know', () => {
    expectFields(fixture, ['description', 'syncKey', 'newToken', 'tokens', 'items', 'deletions', 'situations'], 'the fixture');
    for (const { name, ...given } of fixture.tokens) {
      expectFields(given, ['item', 'token'], name);
      expectFields(given.item, ['kind', 'id', 'date', 'contentHash'], name);
    }
    for (const { name, ...given } of fixture.items) {
      expectFields(given, ['item', 'prepared', 'notBrought'], name);
      expectFields(given.item, ['kind', 'id', 'date', 'contentHash', 'parentHash', 'hashChain', 'acceptedToken', 'unsent', 'onlyBinned', 'deletedElsewhere'], name);
    }
    for (const { name, ...given } of fixture.deletions) {
      expectFields(given, ['deletion', 'server', 'outcome', ...(given.outcome === 'send' ? ['chain'] : [])], name);
      expectFields(given.deletion, ['kind', 'id', 'deletedAt'], name);
      expectFields(given.server, given.server.state === 'live' ? ['state', 'modifiedAt', 'chain'] : ['state'], name);
    }
    for (const { name, ...given } of fixture.situations) {
      expectFields(given, ['vault', 'device', 'situation'], name);
      expectFields(given.device, ['hasSynced', 'generation', 'keyId', 'highestGeneration', 'pendingKeyId'], name);
      if (given.vault) expectFields(given.vault, ['state', 'generation', 'keyId', 'wrappedKey', 'keyUpdatedAt', 'move', 'sealedSync'], name);
    }
  });

  it('expects every answer somewhere', () => {
    expect(new Set(fixture.items.map(({ notBrought }) => notBrought))).toEqual(new Set(['upload', 'leave']));
    expect(new Set(fixture.deletions.map(({ outcome }) => outcome))).toEqual(new Set(['send', 'drop']));
    expect(new Set(fixture.situations.map(given => given.situation))).toEqual(new Set(Object.keys(SITUATIONS)));
  });

  it.each(fixture.tokens)('token: $name', async ({ item, token }) => {
    expect(await tokenBeforeJoining(item, keys)).toBe(token);
  });

  it.each(fixture.items)('before the pull: $name', async ({ item, prepared }) => {
    expect(await prepareToJoin(item, fixture.newToken, keys)).toEqual(prepared);
  });

  it.each(fixture.items)('after the pull: $name', ({ item, notBrought }) => {
    expect(afterFullPull({ ...item, brought: false })).toBe(notBrought);
    expect(afterFullPull({ ...item, brought: true })).toBe('leave');
  });

  it.each(fixture.deletions)('old deletion: $name: $outcome', async ({ deletion, server, outcome, chain }) => {
    expect(await settleOldDeletion(deletion, server, keys)).toEqual(outcome === 'send' ? { outcome, chain } : { outcome });
  });

  it('starts the chain of every deletion that is sent with its token', async () => {
    for (const { name, deletion, chain } of fixture.deletions) {
      if (!chain) continue;
      const { deletedAt: date, ...item } = deletion;
      expect(chain[0], name).toBe(await tokenBeforeJoining({ ...item, date }, keys));
    }
  });

  it.each(fixture.situations)('situation: $name: $situation', given => {
    expect(situation(given.vault, given.device)).toBe(given.situation);
  });
});
