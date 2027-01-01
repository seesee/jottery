/**
 * Changes of the password in random orders: with requests and replies that are lost, the app
 * stopped, other devices, a server that is put back, and two or three things at once. In the end
 * the server's key opens with the password that this device was given last, unless another device
 * wrote it, and then a look with the password says so.
 *
 * More orders: `SEEDS=5000 FROM=1 npx vitest run sealedVault.random`. One that fails names its seed.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { closeVault, joinedVault, type JoinedVault } from '../../test/sealedVault';
import { KEY_ID, OTHER_KEY_ID, OTHER_SYNC_KEY, SYNC_KEY } from '../../test/secrets';
import { STORES, writeTogether } from './db';
import { encryptionRepository } from './encryptionRepository';
import type * as Format from './sealedFormat';
import { checkServerPassword, putFirstKey, readSituation, sendOwedKey, wrapAllForServer } from './sealedVault';
import { startMoveIn, storedKeyOf, syncRepository } from './syncRepository';
import type * as VaultPassword from './vaultPassword';
import type { EncryptionMetadata } from '../types';
import { joinAtOnce } from '../../test/joinAtOnce';

interface Wrapped { password: string; n: number; key?: number[] }

// Wrapping takes half a second by design. Here it is cheap, and says what it opens with
vi.mock('./sealedFormat', async original => {
  const real = await original<typeof Format>();
  let n = 0;
  return {
    ...real,
    wrapSyncKey: async (key: Uint8Array, password: string) => JSON.stringify({ password, n: ++n, key: [...key] }),
    unwrapSyncKey: async (text: string, password: string) => {
      const { password: its, key } = JSON.parse(text) as Wrapped;
      if (its !== password) throw new real.SealedDataError('wrongPassword', 'no');
      return key ? new Uint8Array(key) : SYNC_KEY;
    },
  };
});

// So does the vault itself
vi.mock('./vaultPassword', async original => ({
  ...await original<typeof VaultPassword>(),
  envelopeOpenedBy: async (password: string) => {
    const envelope = await encryptionRepository.getMetadata();
    return envelope?.localWrappedMaster === password ? envelope : null;
  },
}));
const asMetadata = (password: string) => ({ localWrappedMaster: password } as EncryptionMetadata);

const SEEDS = Number(process.env.SEEDS ?? 150);
const FROM = Number(process.env.FROM ?? 1);

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  vi.restoreAllMocks();
  await closeVault();
});

/** mulberry32 */
function randomFrom(seed: number): () => number {
  let state = seed;
  return () => {
    state = (state + 0x6D2B79F5) | 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 2 ** 32;
  };
}

async function play(seed: number, { isAtOnce, knowsTime, hasMade }: { isAtOnce: boolean; knowsTime: boolean; hasMade?: boolean }): Promise<void> {
  const random = randomFrom(seed);
  const pick = (count: number) => Math.floor(random() * count);
  const { server, account } = vault;
  const theirs = () => server.vaultOf(account);
  const passwordThere = () => (JSON.parse(theirs().wrappedKey) as Wrapped).password;
  const log: string[] = [];
  let count = 0;
  let password = 'at first';
  let older = password;
  let isOfAnother = true;
  /** To a key that this device had sent before its newest. A sync can't tell without the password */
  let isPutBack = false;
  /** What this device has had there, for a server that is put back */
  const before: { wrappedKey: string; keyUpdatedAt: string }[] = [];
  const put = (wrappedKey: string, keyUpdatedAt: string) => Object.assign(theirs(), { wrappedKey, keyUpdatedAt });
  const moment = async () => { for (let n = isAtOnce ? pick(12) : 0; n > 0; n--) await new Promise(resolve => setImmediate(resolve)); };

  server.before = server.after = undefined;
  await encryptionRepository.setMetadata(asMetadata(password));
  Object.assign(theirs(), { state: 'ready', generation: 1, keyId: KEY_ID });
  put(JSON.stringify({ password, n: 0 }), `start ${seed}`);
  await joinAtOnce(SYNC_KEY, 1, KEY_ID, knowsTime ? theirs().keyUpdatedAt : undefined);

  /** The account was emptied since, and has the key that this device made and hasn't joined with */
  const key = hasMade ? [...OTHER_SYNC_KEY] : [...SYNC_KEY];
  let isOverwritten = false;
  if (hasMade) {
    isOfAnother = false;
    Object.assign(theirs(), { generation: 2, keyId: OTHER_KEY_ID });
    const wrappedPendingKey = await storedKeyOf(OTHER_SYNC_KEY);
    const ownKeys = [btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(theirs().wrappedKey)))))];
    await writeTogether([STORES.SEALED_MOVE], tx => startMoveIn(tx, { wrappedPendingKey, generation: 2, keyId: OTHER_KEY_ID, purpose: 'firstKey', ownKeys }));
  }

  const isPut = ({ method }: FakeRequest) => method === 'PUT';
  server.before = async request => {
    await moment();
    const chance = random();
    if (chance < 0.12) { log.push(`unsent ${request.method}`); throw new TypeError('offline'); }
    if (chance < 0.15 && isPut(request)) { log.push('vault_changed'); return new Response('{"code":"vault_changed"}', { status: 409 }); }
    return undefined;
  };
  server.after = async request => {
    const { wrappedKey, keyUpdatedAt } = theirs();
    if (isPut(request) && (request.body as { wrappedKey: string }).wrappedKey === wrappedKey) {
      isOverwritten ||= isOfAnother;
      isOfAnother = isPutBack = false;
      before.push({ wrappedKey, keyUpdatedAt });
      log.push(`has ${passwordThere()}`);
    }
    await moment();
    if (random() < 0.12) { log.push(`unheard ${request.method}`); throw new TypeError('lost'); }
    return undefined;
  };

  const steps: Record<string, () => Promise<unknown>> = {
    change: async () => {
      const next = `mine ${++count}`;
      for (let isStored = false; !isStored;) {
        const owe = await wrapAllForServer(next);
        isStored = await writeTogether([STORES.ENCRYPTION, STORES.SEALED_SYNC, STORES.SEALED_MOVE], async tx => {
          const isOwed = await owe(tx);
          if (isOwed) {
            await encryptionRepository.setMetadataIn(tx, asMetadata(next));
            older = password;
            password = next;
          }
          return isOwed;
        });
      }
      return random() < 0.2 ? 'and the app stops' : sendOwedKey(undefined, next);
    },
    elsewhere: async () => {
      const next = random() < 0.4 ? password : `theirs ${++count}`;
      isOfAnother = true;
      isPutBack = false;
      put(JSON.stringify({ password: next, n: -++count, key }), `elsewhere ${count}`);
      return next;
    },
    putBack: async () => {
      if (before.length === 0) return undefined;
      const { wrappedKey, keyUpdatedAt } = before[pick(before.length)];
      isOfAnother = false;
      isPutBack = true;
      put(wrappedKey, keyUpdatedAt);
      return passwordThere();
    },
    sync: async () => { await readSituation(); return sendOwedKey(); },
    check: () => checkServerPassword(password),
    // By a tab that was unlocked with it, before another one changed it
    checkOlder: () => checkServerPassword(older),
  };
  if (hasMade) {
    steps.again = async () => (await putFirstKey(password)).isStored;
    steps.againOlder = async () => (await putFirstKey(older)).isStored;
  }
  const names = ['change', 'change', 'elsewhere', ...(hasMade ? ['again', 'againOlder'] : ['putBack']), 'sync', 'sync', 'check', 'checkOlder'];
  const step = async () => {
    const name = names[pick(names.length)];
    log.push(name);
    log.push(`${name}: ${await steps[name]().catch((error: { reason?: string }) => error.reason ?? error)}`);
  };
  for (let n = 0; n < 7; n++) await Promise.all(Array.from({ length: isAtOnce ? 2 + pick(2) : 1 }, step));

  server.before = server.after = undefined;
  await readSituation();
  const story = `seed ${seed}: ${log.join(' | ')}`;
  if (hasMade) {
    // Nothing is owed for the key from before any more, or it is refused
    await sendOwedKey().catch((error: unknown) => { expect(error, story).toMatchObject({ reason: 'vault_changed' }); });
    expect(isOverwritten, story).toBe(false);
    expect((JSON.parse(theirs().wrappedKey) as Wrapped).key ?? key, story).toEqual(key);
    expect((await syncRepository.getMove())?.owedWrappedKey, story).toBeUndefined();
    if (!isOfAnother) expect(passwordThere(), story).toBe(password);
    return;
  }
  const standing = await sendOwedKey();
  if (!isOfAnother && !isPutBack) {
    expect(passwordThere(), story).toBe(password);
    // Of two tabs that send the same key just as another device writes one, the later can take it
    // for lost to that. The look with the password below says that it isn't
    if (!isAtOnce) expect(standing, story).toBe('inStep');
  }
  // Whoever has the password at hand finds out in any case, and puts right what is this device's own
  const answer = await checkServerPassword(password);
  const opens = passwordThere() === password;
  expect(answer, story).toBe(opens ? 'inStep' : 'changedElsewhere');
  if (!isOfAnother) expect(opens, story).toBe(true);
}

it.each([
  { isAtOnce: false, knowsTime: true }, { isAtOnce: false, knowsTime: false }, { isAtOnce: true, knowsTime: true }, { isAtOnce: true, knowsTime: false },
  { isAtOnce: false, knowsTime: true, hasMade: true }, { isAtOnce: true, knowsTime: true, hasMade: true },
])('the server\'s key opens with the last password, or that is known: %j', async how => {
  for (let seed = FROM; seed < FROM + SEEDS; seed++) await play(seed, how);
}, 600_000);
