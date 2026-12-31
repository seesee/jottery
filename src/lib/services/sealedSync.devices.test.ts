/**
 * Two and three devices of one account at random, each a whole client: every change that the
 * interface offers, several notes at once, with syncs that lose their connection, are cut off or
 * have somebody at work in the middle. The server is honest. In the end all have the same.
 *
 * More seeds than the suite runs: `SEEDS=5000 FROM=201 npx vitest run sealedSync.devices`. One that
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

const SEEDS = Number(process.env.SEEDS ?? 200);
const FROM = Number(process.env.FROM ?? 1);
/** Each is a test of its own, so that no one of them takes long */
const AT_ONCE = 25;

let home: Household | undefined;
afterEach(() => { home?.close(); home = undefined; });

/**
 * Without the deletions, and the numbers in a note's history: each device counts for itself, a
 * backup gives a number that two versions share to one of them, and neither is a change
 */
const comparable = (all: Map<string, Body>) => Object.fromEntries([...all].filter(([, { type }]) => type !== 'deletion')
  .map(([name, body]) => [name, body.type === 'note' || body.type === 'version' ? { ...body, version: 0 } : body] as const).sort(([a], [b]) => a.localeCompare(b)));

async function run(seed: number): Promise<void> {
  home = new Household(seed);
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
    const [here, there] = [comparable(await home.bodies()), comparable(await home.onServer())];
    expect(lacking(here, there), `what ${device.name} lacks at once`).toEqual([]);
    returned += lacking(here, there, false).length;
  }
  if (returned > 0) {
    Household.count('versions of a note that is back, lacking for a month', returned);
    await home.aMonthLater();
  }

  const server = comparable(await home.onServer());
  for (const device of home.devices) {
    await home.use(device);
    const here = comparable(await home.bodies());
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
    expect([...inNotes].filter(id => !stored.has(id)), `files that ${device.name} lacks`).toEqual([]);
    // Those of old versions are fetched when somebody asks for the version
    const { blobs } = home.server.vaultOf(device.account);
    const nowhere = [...named].filter(id => !stored.has(id) && !blobs.has(id));
    // A version goes up before its file if the sync ends there or its note waits in a conflict,
    // and then somebody can delete the note for good, and the only copy of the file with it
    const { deletedFiles } = home;
    expect(nowhere.filter(id => !deletedFiles.has(id)), `files of ${device.name} that nobody has`).toEqual([]);
    if (nowhere.length) Household.count('a file deleted with its note before it went up, which old versions elsewhere name', nowhere.length);
    expect([...stored].filter(id => !named.has(id) && !device.strays.has(id)), `files that ${device.name} keeps for nothing`).toEqual([]);

    const before = await home.dump();
    home.server.requests = [];
    const outcome = await home.syncInPeace();
    expect(outcome.lackingFiles).toEqual([]);
    expect(home.server.requests.map(({ method, path }) => `${method} ${path}`), `${device.name} has nothing left to send`).toEqual(['GET /api/v2/vault', 'POST /api/v2/sync/pull']);
    expect(await home.dump(), `${device.name} has nothing left to store`).toBe(before);
  }
  expect(home.leaks, 'files that something left behind').toEqual([]);
  expect(await home.lostTexts(), 'texts that are nowhere').toEqual([]);
}

afterAll(() => {
  if (process.env.SEEDS) process.stdout.write(`${JSON.stringify(Object.fromEntries([...Household.done].sort()))}\n`);
});

const firsts = Array.from({ length: Math.ceil(SEEDS / AT_ONCE) }, (_, n) => FROM + n * AT_ONCE);
it.each(firsts)('every device ends with the same, and no text is lost (from seed %i)', async first => {
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  const failed: string[] = [];
  for (let seed = first; seed < Math.min(first + AT_ONCE, FROM + SEEDS); seed++) {
    try {
      await run(seed);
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
}, 30_000);
