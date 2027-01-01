/**
 * Two and three devices of one account at random, each a whole client: every change that the
 * interface offers, several notes at once, with syncs that lose their connection, are cut off or
 * have somebody at work in the middle. The server is honest. In the end all have the same.
 *
 * The suite runs only a few. Many more: `SEEDS=300 FROM=1 npx vitest run sealedSync.devices`. One that
 * fails says what was done, in order.
 */
import { afterAll, afterEach, expect, it, vi } from 'vitest';

import { Household } from '../../test/devices';
import type { Body } from './sealedBody';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

/** A note that another device deletes goes into the bin instead if it is one of many. In some runs two are many */
const guard = vi.hoisted(() => ({ minimum: 10 }));
vi.mock('../constants', async importOriginal => ({
  ...await importOriginal<typeof import('../constants')>(),
  get MASS_DELETION_MINIMUM() { return guard.minimum; },
}));

/** Of each kind, so that all four take less than five seconds. CI runs 200. Run some hundreds of others after a change to the sync, which is what finds the rare ones */
const SEEDS = Number(process.env.SEEDS ?? 5);
const FROM = Number(process.env.FROM ?? 201);
/** Each is a test of its own, so that no one of them takes long */
const AT_ONCE = 10;
/**
 * Ten lives take some 5 s on a fast machine, and many times that on a busy one or on CI's runners,
 * where they are all there is to run. Only one that never ends is to be stopped
 */
const LIMIT_MS = process.env.SEEDS ? 180_000 : 30_000;

let home: Household | undefined;
let living = '';
afterEach(() => {
  // Each closes its own. One that is still there ran out of time, which by itself names no seed
  if (home) process.stderr.write(`${living} hasn't ended:\n${home.log.join('\n')}\n`);
  home?.close();
  home = undefined;
});

/**
 * Without the deletions, and the number that a note is at: each device counts for itself, which is no change
 */
const comparable = (all: Map<string, Body>, isOld = false) => Object.fromEntries([...all].filter(([, { type }]) => type !== 'deletion')
  .map(([name, body]) => [name, { ...body, ...(body.type === 'note' && { version: 0 }), ...(isOld && fromBefore(body)) } as Body] as const)
  .sort(([a], [b]) => a.localeCompare(b)));

/** What an item from before they joined has otherwise on each device, and no device can tell or needs to */
function fromBefore(body: Body): Partial<Body> {
  // Each made it itself, with a date and a parent that nothing goes by, and version 1 never sent its colour
  if (body.type === 'version') return { createdAt: '', syncedAt: '', color: undefined, parentHash: undefined, version: 0 };
  // The same time can be written in two ways, with a zero for the milliseconds or without
  const same = (date: string) => new Date(date).toISOString();
  return body.type === 'search' ? { createdAt: same(body.createdAt), modifiedAt: same(body.modifiedAt) } : {};
}

async function run(seed: number, isOld: boolean, isMoving: boolean): Promise<void> {
  home = new Household(seed, { isOld, isMoving });
  guard.minimum = seed % 4 ? 10 : 1;
  await home.open(seed % 2 ? 2 : 3);
  await home.liveOn(20 + seed % 20);
  await home.settleDown();

  /** What one of these has and the other hasn't, but for the history of a note that is back */
  const lacking = (one: Record<string, Body>, other: Record<string, Body>, isAllowed = true) =>
    Object.entries(other).filter(([name, body]) => !(name in one) && !(isAllowed && isReturned(body))).map(([name]) => name);
  const isReturned = (body: Body) => body.type === 'version' && home!.deleted.has(body.noteId);

  // The server throws a note's history away with it, and so does the device that deletes it. If the
  // note is back, as another device had changed it, that device gets those of its versions that
  // are new, and the others when it pulls everything. A third one can't tell that the
  // server hasn't got those any more that it had sent, or had from there, and keeps them to itself.
  let returned = 0;
  for (const device of home.devices) {
    await home.use(device);
    const [here, there] = [comparable(await home.bodies(), isOld), comparable(await home.onServer(), isOld)];
    expect(lacking(here, there), `what ${device.name} lacks at once`).toEqual([]);
    returned += lacking(here, there, false).length;
  }
  if (returned > 0) {
    Household.count('versions of a note that is back, lacking for a month', returned);
    await home.aMonthLater();
  }

  const server = comparable(await home.onServer(), isOld);
  for (const device of home.devices) {
    await home.use(device);
    const here = comparable(await home.bodies(), isOld);
    expect(lacking(here, server, false), `what ${device.name} lacks`).toEqual([]);
    expect(lacking(server, here), `what only ${device.name} has`).toEqual([]);
    const onlyHere = lacking(server, here, false);
    if (onlyHere.length) Household.count('versions of a note that is back, which only one device has', onlyHere.length);
    onlyHere.forEach(name => { delete here[name]; });
    const spell = (all: Record<string, Body>) => Object.entries(all).flatMap(([name, body]) => Object.entries(body).map(([field, value]) => `${name} ${field}: ${JSON.stringify(value)}`));
    const there = new Set(spell(server));
    expect(spell(here).filter(line => !there.has(line)), `what ${device.name} has otherwise than the server`).toEqual([]);
    expect(here, `${device.name} has what the server has`).toEqual(server);

    const { named, inNotes, stored } = await home.files();
    const { blobs } = home.server.vaultOf(device.account);
    // The note went up and its file didn't, and then the only device that had it got an old backup, or its person deleted the note for good
    const { leftFiles } = home;
    const isLeft = (id: string) => leftFiles.has(id) && !stored.has(id) && !blobs.has(id);
    expect([...inNotes].filter(id => !stored.has(id) && !isLeft(id)), `files that ${device.name} lacks`).toEqual([]);
    // Those of old versions are fetched when somebody asks for the version
    const nowhere = [...named].filter(id => !stored.has(id) && !blobs.has(id));
    expect(nowhere.filter(id => !isLeft(id)), `files of ${device.name} that nobody has`).toEqual([]);
    if (nowhere.length) Household.count('a file that was only on a device that lost it or deleted it', nowhere.length);
    expect([...stored].filter(id => !named.has(id) && !device.strays.has(id)), `files that ${device.name} keeps for nothing`).toEqual([]);

    const before = await home.dump();
    home.server.requests = [];
    const outcome = await home.syncInPeace();
    expect((outcome.lackingFiles ?? []).flatMap(({ attachmentIds }) => attachmentIds).filter(id => !isLeft(id))).toEqual([]);
    // The app asks once for a file that nobody has, but all devices of this test are one app
    const requests = home.server.requests.filter(({ method, path }) => method !== 'GET' || !isLeft(path.split('/').at(-1)!));
    expect(requests.map(({ method, path }) => `${method} ${path}`), `${device.name} has nothing left to send`).toEqual(['GET /api/v2/vault', 'POST /api/v2/sync/pull']);
    expect(await home.dump(), `${device.name} has nothing left to store`).toBe(before);
  }
  expect(home.leaks, 'files that something left behind').toEqual([]);
  expect(await home.allFaults(), 'what a device lost or was told falsely').toEqual([]);
  expect(await home.lostTexts(), 'texts that are nowhere').toEqual([]);
  expect(await home.broughtBack(), 'notes that were deleted for good').toEqual([]);
}

afterAll(() => {
  if (process.env.SEEDS) process.stdout.write(`${JSON.stringify(Object.fromEntries([...Household.done].sort()))}\n`);
});

const firsts = Array.from({ length: Math.ceil(SEEDS / AT_ONCE) }, (_, n) => FROM + n * AT_ONCE);
it.each([
  ...firsts.map(first => ['every device ends with the same, and no text is lost', first, false, false] as const),
  // Each joins when it next syncs, whatever it holds by then, and is stopped as in any other sync
  ...firsts.map(first => ['the same of devices that had synced with version 1, and join', first, true, false] as const),
  // One of them moves the account, in pieces, and gives it another key once or twice
  ...firsts.map(first => ['the same if one of them moves the account', first, true, true] as const),
  ...firsts.map(first => ['the same if the account is given another key', first, false, true] as const),
])('%s (from seed %i)', async (_, first, isOld, isMoving) => {
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  const failed: string[] = [];
  for (let seed = first; seed < Math.min(first + AT_ONCE, FROM + SEEDS); seed++) {
    living = `seed ${seed}${isOld ? ', from version 1' : ''}${isMoving ? ', moving' : ''}`;
    try {
      await run(seed, isOld, isMoving);
    } catch (error) {
      const { message, actual } = error as Error & { actual?: unknown };
      const found = Array.isArray(actual) ? `\n${actual.join('\n')}` : '';
      failed.push(`seed ${seed}: ${message}${found}\n\n${home?.log.join('\n')}`);
    } finally {
      home?.close();
      home = undefined;
    }
  }
  if (failed.length) throw new Error(`${failed.length} failed. ${failed.join('\n\n')}`);
}, LIMIT_MS);
