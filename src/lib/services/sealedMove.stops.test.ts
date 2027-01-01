/**
 * A move with everything in it, stopped after each of its requests and each of its transactions,
 * as if the app was closed there, and then carried on by the same device or taken over by another.
 * Something else also happens at each point. They are counted in an undisturbed run, not listed here.
 * Some take several seconds, as each has a whole account moved once or twice for every point.
 */
import { IDBFactory } from 'fake-indexeddb';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { agreeing, oldNote, oldVersion, oldWorld, openAccount, plantBad, plantMuch, plantOld, quickPasswords, rowsLeft, sealedWorld, wrappedOld, type OldWorld } from '../../test/movingVault';
import { connect, oldNote as localNote, setPassword } from '../../test/oldVault';
import { actAt, closeAt, points, reset, worthActingAt, type Point } from '../../test/points';
import { closeVault, ID, noteBody, pushes, sealed, synced, type JoinedVault } from '../../test/sealedVault';
import { LOCAL_KEY, OTHER_PASSWORD, PASSWORD, THIRD_PASSWORD } from '../../test/secrets';
import type { TestAccount } from '../../test/sealedAcceptance';
import { closeDB, getDB, initDB, STORES } from './db';
import { changePassword } from './initService';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { join } from './sealedJoin';
import { giveUpMove, runMove, type MoveOutcome, type MovePurpose } from './sealedMove';
import { syncSealed } from './sealedSync';
import { checkServerPassword } from './sealedVault';
import { syncRepository } from './syncRepository';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

const factory = globalThis.indexedDB;
beforeEach(() => quickPasswords());
afterEach(async () => {
  reset();
  closeDB();
  globalThis.indexedDB = factory;
  await closeVault();
  vi.restoreAllMocks();
});

const pace = { now: () => 0, wait: async () => {} };
const runIt = async (purpose: MovePurpose, password = PASSWORD, takeOver = false) =>
  (await agreeing(agreed => runMove({ purpose, password, takeOver, agreed, copyNotes: true, pace, sync: async () => {} }))).outcome;

/** The app can also be closed after each request */
function countRequests<Of extends JoinedVault>(world: Of): Of {
  world.server.after = async () => { await points.pass?.('request'); return undefined; };
  return world;
}

/** An account with everything, and a device that also has a note that only it has */
const arranged: Record<MovePurpose, () => Promise<JoinedVault>> = {
  async upgrade() {
    const world = countRequests(await oldWorld());
    await plantMuch(world);
    await plantBad(world);
    // Its token is made under the key of the move, which is another one on the device that takes over
    await plantOld(world, { versions: [await oldVersion('my-note', 2, { contentHash: undefined })] });
    await getDB().put(STORES.NOTES, await localNote(7, { text: 'only here', needsSync: true }));
    return world;
  },
  async replaceKey() {
    const world = countRequests(await sealedWorld());
    await synced(world);
    await getDB().put(STORES.NOTES, await localNote(7, { text: 'only here', needsSync: true }));
    return world;
  },
};
const generationAfter = { upgrade: 1, replaceKey: 2 };

/** What the account says to everybody, and what this device has of it */
async function everything({ server, account }: JoinedVault, password = PASSWORD) {
  const { items, files } = await openAccount(server, account, password);
  const db = getDB();
  const notes = await Promise.all((await db.getAllKeys(STORES.NOTES)).map(async id => [id, (await noteService.getNote(id as string))?.content]));
  return {
    items: [...items].map(([name, { body, blobs, noteId, ancestors }]) =>
      [name, withoutTokens(body), [...blobs].sort(), noteId, ...(isMoved(name) ? [ancestors.length] : [])]).sort(),
    files, notes, versions: await db.getAllKeys(STORES.NOTE_VERSIONS), searches: await db.getAllKeys(STORES.SAVED_SEARCHES),
    attachments: await db.getAllKeys(STORES.ATTACHMENTS), rows: await rowsLeft(), generation: (await syncRepository.getSealedDevice())?.generation,
  };
}

/** What only this device has is joined with the account, which adds to its chain each time that it is begun again */
const isMoved = (name: string) => /-0000000000\d\d/.test(name) && !name.includes(ID(7));
/** Hashes that are made under the account's key, which is another one in every run */
const withoutTokens = (body: { type: string }): unknown => JSON.parse(JSON.stringify(body, (name, value: unknown) =>
  name === 'hashChain' || name === 'parentHash' ? undefined : value).replace(/"[\w-]{22}"/g, '"made under the key"'));

type Everything = Awaited<ReturnType<typeof everything>>;

const isIn = async (purpose: MovePurpose) => ((await syncRepository.getSealedDevice())?.generation ?? 0) >= generationAfter[purpose] && !await syncRepository.getMove();

/** The app starts again, and comes to where it would have been without the stop */
async function goesOn(world: JoinedVault, purpose: MovePurpose, label: string): Promise<void> {
  reset();
  if (!await isIn(purpose)) {
    const outcome = await runIt(purpose);
    if ('error' in outcome) throw outcome.error;
    expect(outcome, label).toMatchObject({ state: 'done', join: { state: 'joined' } });
  }
  await synced(world);
  world.server.requests = [];
  await synced(world);
  expect(pushes(world), label).toEqual([]);
}

async function undisturbed(purpose: MovePurpose): Promise<{ all: Point[]; end: unknown }> {
  const world = await arranged[purpose]();
  const all: Point[] = [];
  points.pass = async point => { all.push(point); };
  expect(await runIt(purpose)).toMatchObject({ state: 'done' });
  reset();
  await goesOn(world, purpose, 'undisturbed');
  const end = await everything(world);
  await closeVault();
  return { all, end };
}

describe.each(['upgrade', 'replaceKey'] as const)('%s', purpose => {
  it('that is stopped at any point comes to the same end when the app starts again, even if it is stopped once more', async () => {
    const { all, end } = await undisturbed(purpose);
    const stops = all.filter(point => point !== 'reading');
    expect(stops.filter(point => point === 'request').length).toBeGreaterThan(15);
    expect(stops.filter(point => point === 'writing').length).toBeGreaterThan(15);
    for (let point = 1; point <= stops.length; point++) {
      for (const second of [0, point % 7 + 1, point * 31 % stops.length + 1]) {
        const label = `after ${stops[point - 1]} ${point} of ${stops.length}, and then ${second}`;
        const world = await arranged[purpose]();
        closeAt(point);
        await runIt(purpose);
        expect(points.isClosed, label).toBe(true);
        if (second) {
          points.isClosed = false;
          if (!await isIn(purpose)) {
            closeAt(second);
            await runIt(purpose);
          }
        }
        await goesOn(world, purpose, label);
        expect(await everything(world), label).toEqual(end);
        await closeVault();
      }
    }
  }, 300_000);

  it('that is stopped at any point can be given up, or has gone through', async () => {
    const { all, end } = await undisturbed(purpose);
    const stops = all.filter(point => point !== 'reading');
    const ends = { gaveUp: 0, committed: 0 };
    for (let point = 1; point <= stops.length; point++) {
      const label = `after ${stops[point - 1]} ${point} of ${stops.length}`;
      const world = await arranged[purpose]();
      const { state } = world.server.vaultOf(world.account);
      closeAt(point);
      await runIt(purpose);
      reset();
      const move = await syncRepository.getMove();
      if (move) {
        const gaveUp = await giveUpMove(move.moveId!, { pace });
        expect(['gaveUp', 'committed'], label).toContain(gaveUp.state);
        ends[gaveUp.state as 'gaveUp']++;
        if (gaveUp.state === 'gaveUp') {
          expect([world.server.vaultOf(world.account).state, world.server.vaultOf(world.account).move, await rowsLeft()], label).toEqual([state, null, 0]);
        }
      }
      await goesOn(world, purpose, label);
      // A generation is used once, so one that was given up is skipped
      expect({ ...await everything(world), generation: generationAfter[purpose] }, label).toEqual(end);
      await closeVault();
    }
    expect(ends.gaveUp).toBeGreaterThan(10);
    expect(ends.committed).toBeGreaterThan(1);
  }, 300_000);

  it('that is stopped at any point can be taken over by another device, and the first one then joins', async () => {
    const { all, end: undisturbedEnd } = await undisturbed(purpose);
    const stops = all.filter(point => point !== 'reading');
    const seen = new Set<string>();
    for (let point = 1; point <= stops.length; point++) {
      const label = `after ${stops[point - 1]} ${point} of ${stops.length}`;
      const world = await arranged[purpose]();
      const { server, account } = world;
      const other = server.account(account);
      const old = server.vaultOf(account).generation > 0 ? await otherDevice(other, world) : undefined;
      closeAt(point);
      await runIt(purpose);
      reset();

      // The second has its own vault, with the same key
      const first = globalThis.indexedDB;
      await openVault(old ?? new IDBFactory());
      if (!old) await connectAs(other);
      server.forgetActivity(account);
      const outcome = await runIt(purpose, PASSWORD, true);
      seen.add(outcome.state);
      if (outcome.state !== 'done') {
        expect(outcome, label).toMatchObject({ state: 'stopped', reason: 'needsKey' });
        expect(await join(PASSWORD), label).toMatchObject({ state: 'joined' });
      }
      await synced({ ...world, account: other });

      await openVault(first);
      if (!await isIn(purpose)) {
        const first = await runIt(purpose);
        if (first.state !== 'done') {
          expect(first, label).toMatchObject({ state: 'stopped', reason: 'needsKey' });
          expect(await join(PASSWORD), label).toMatchObject({ state: 'joined' });
        }
      }
      await synced(world);
      const end = await everything(world) as Everything;
      expect(end.rows, label).toBe(0);
      expect([end.items, end.files], label).toEqual([(undisturbedEnd as Everything).items, (undisturbedEnd as Everything).files]);
      await closeVault();
    }
    expect(seen).toEqual(new Set(['done', 'stopped']));
  }, 300_000);

  it('that the app is locked in at any point goes on once it is opened again', async () => {
    const { all, end } = await undisturbed(purpose);
    let locked = 0;
    const chosen = worthActingAt(all);
    for (const point of chosen) {
      const label = `after ${all[point - 1]} ${point} of ${all.length}`;
      const world = await arranged[purpose]();
      const key = keyManager.getMasterKey()!;
      actAt(point, async () => keyManager.clearMasterKey());
      const outcome = await runIt(purpose);
      const reason = reasonOf(outcome);
      expect([undefined, 'locked'], label).toContain(reason);
      if (reason) locked++;
      keyManager.setMasterKey(key);
      await goesOn(world, purpose, label);
      expect(await everything(world), label).toEqual(end);
      await closeVault();
    }
    expect(locked).toBeGreaterThan(chosen.length / 2);
  }, 300_000);

  it('has in it whatever another device sends at any point that the server takes', async () => {
    const { all } = await undisturbed(purpose);
    let sent = 0;
    for (const point of worthActingAt(all)) {
      const label = `after ${all[point - 1]} ${point} of ${all.length}`;
      const world = await arranged[purpose]();
      const { server, account, keys } = world;
      let isSent = false;
      actAt(point, async () => {
        if (server.vaultOf(account).generation >= generationAfter[purpose]) return; // it would be refused, and go up once that device has joined
        isSent = true;
        if (purpose === 'upgrade') await plantOld(world as OldWorld, { notes: [await oldNote(1, { text: 'theirs' }), await oldNote(90)], files: [43] });
        else for (const body of [noteBody({ content: 'theirs' }), noteBody({ id: ID(90) })]) server.plant(account, await sealed(keys, body));
      });
      expect(await runIt(purpose), label).toMatchObject({ state: 'done', join: { state: 'joined' } });
      if (isSent) {
        sent++;
        const { items } = await openAccount(server, account);
        expect(items.get(`note ${ID(1)}`)?.body, label).toMatchObject({ content: 'theirs' });
        expect(items.has(`note ${ID(90)}`), label).toBe(true);
      }
      await closeVault();
    }
    expect(sent).toBeGreaterThan(15);
  }, 300_000);

  it('leaves the account with the password that this device has, if that is changed at any point', async () => {
    const { all } = await undisturbed(purpose);
    const states = new Set<string>();
    for (const point of worthActingAt(all)) {
      const label = `after ${all[point - 1]} ${point} of ${all.length}`;
      const world = await arranged[purpose]();
      let changed: unknown;
      actAt(point, async () => { changed = await changePassword(PASSWORD, OTHER_PASSWORD).catch((error: unknown) => error); });
      let outcome = await runIt(purpose);
      states.add(outcome.state);
      if (['needsPassword', 'wrongPassword'].includes(outcome.state === 'done' ? outcome.join.state : outcome.state)) outcome = await runIt(purpose, OTHER_PASSWORD);
      expect(changed, label).not.toBeInstanceOf(Error);
      expect(outcome, label).toMatchObject({ state: 'done', join: { state: 'joined' } });
      for (let syncs = 0; syncs < 2; syncs++) await synced(world);
      await openAccount(world.server, world.account, OTHER_PASSWORD);
      const device = await syncRepository.getSealedDevice();
      expect([device?.passwordChangedElsewhere, device?.owedKey], label).toEqual([undefined, undefined]);
      await closeVault();
    }
    expect(states.has('done')).toBe(true);
  }, 300_000);

  // Or the account would be under a password that was given up, with nobody told
  it('leaves a password that was chosen for the account alone, if this vault\'s is changed at any point after the commit', async () => {
    let moments = 0;
    for (let nth = 0, isLate = false; !isLate; nth++) {
      const world = await arranged[purpose]();
      if (purpose === 'upgrade') (world as OldWorld).old.putKey(await wrappedOld(OTHER_PASSWORD));
      let passed = 0;
      let isChanged = false;
      const pass = async () => {
        if (isChanged || world.server.vaultOf(world.account).generation < generationAfter[purpose] || await isIn(purpose) || passed++ < nth) return;
        isChanged = true;
        points.pass = undefined;
        await changePassword(PASSWORD, THIRD_PASSWORD);
      };
      points.pass = pass;
      const outcome = (await agreeing(agreed => runMove({
        purpose, agreed, copyNotes: true, pace, sync: async () => {}, ...(purpose === 'upgrade' ? { password: OTHER_PASSWORD } : { password: PASSWORD, newPassword: OTHER_PASSWORD }),
      }))).outcome;
      reset();
      isLate = !isChanged;
      if (isChanged) moments++;
      expect(outcome, `moment ${nth}`).toMatchObject({ state: 'done', join: { state: 'joined', passwordDiffers: true } });
      for (let syncs = 0; syncs < 2; syncs++) await synced(world);
      if (isChanged) expect(await checkServerPassword(THIRD_PASSWORD), `moment ${nth}`).toBe('changedElsewhere');
      await openAccount(world.server, world.account, OTHER_PASSWORD);
      await closeVault();
    }
    expect(moments).toBeGreaterThan(2);
  }, 300_000);
});

const reasonOf = (outcome: MoveOutcome) =>
  outcome.state === 'stopped' ? outcome.reason : outcome.state === 'done' && outcome.join.state === 'stopped' ? outcome.join.reason : undefined;

describe('a note that two devices have made the same copy of', () => {
  it.each<[string, string | undefined, boolean]>([
    ['with a hash', 'c'.repeat(64), false], ['without one', undefined, false], ['with a hash, and the first has synced it', 'c'.repeat(64), true], ['without one, and the first has synced it', undefined, true],
  ])('is one note, and nobody is asked about it: %s', async (_what, contentHash, isSynced) => {
    const world = await oldWorld();
    const { server, account } = world;
    await plantMuch(world);
    await plantOld(world, { notes: [await oldNote('my-note', { text: '# Kept', contentHash })], versions: [await oldVersion('my-note', 1, { contentHash })] });
    server.before = async ({ path }) => path.endsWith('/commit') ? new Response(JSON.stringify({ error: 'full', code: 'storage_quota_exceeded' }), { status: 507 }) : undefined;
    const { state, copiedNoteIds: [copy] = [] } = await runIt('upgrade');
    expect([state, typeof copy]).toEqual(['overQuota', 'string']);
    server.before = undefined;
    const note = (await getDB().get(STORES.NOTES, copy))!;
    if (isSynced) await getDB().put(STORES.NOTES, { ...note, needsSync: false, serverHash: note.contentHash });

    const first = globalThis.indexedDB;
    await openVault(new IDBFactory());
    const other = server.account(account);
    await connectAs(other);
    server.forgetActivity(account);
    expect(await runIt('upgrade', PASSWORD, true)).toMatchObject({ state: 'done', join: { state: 'joined' } });
    await synced({ ...world, account: other });

    await openVault(first);
    expect(await runIt('upgrade')).toMatchObject({ state: 'stopped', reason: 'needsKey' });
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    await synced(world);
    const states = await getDB().getAll(STORES.SYNC_METADATA) as { conflictData?: unknown }[];
    expect(states.filter(({ conflictData }) => conflictData)).toEqual([]);
    const kept = (await noteService.getAllNotes()).filter(({ content }) => content === '# Kept');
    expect(kept.map(({ id }) => id)).toEqual([copy]);
    expect((await getDB().getAll(STORES.NOTE_VERSIONS)).filter(({ noteId }) => noteId === copy)).toHaveLength(1);
  });
});

/** Put another vault with the same key in this one's place */
async function openVault(database: IDBFactory): Promise<void> {
  closeDB();
  globalThis.indexedDB = database;
  const key = await crypto.subtle.importKey('raw', LOCAL_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: LOCAL_KEY.slice(), derivedAt: Date.now() });
  await initDB();
}
async function connectAs({ apiKey, endpoint }: TestAccount): Promise<void> {
  await setPassword(PASSWORD);
  await connect(apiKey, endpoint);
}
/** One that is in a sealed account already */
async function otherDevice(account: TestAccount, world: JoinedVault): Promise<IDBFactory> {
  const mine = globalThis.indexedDB;
  const database = new IDBFactory();
  await openVault(database);
  await connectAs(account);
  expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
  await syncSealed(account);
  await openVault(mine);
  world.server.requests = [];
  return database;
}
