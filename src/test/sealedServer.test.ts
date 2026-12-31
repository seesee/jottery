import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ACCEPTANCE_CASES, device, wireItem } from './sealedAcceptance';
import { FakeSealedServer } from './fakeSealedServer';

let server: FakeSealedServer;
beforeEach(() => {
  server = new FakeSealedServer();
  vi.stubGlobal('fetch', server.fetch);
});

describe('the server that the tests sync with', () => {
  it.each(Object.entries(ACCEPTANCE_CASES))('%s', async (_name, run) => {
    await run(device(server.account()));
  }, 30_000);

  it('stores nothing past the quota but deletions', async () => {
    const mine = device(server.account());
    const held = wireItem();
    await mine.push(held);
    server.isFull = true;
    expect(await mine.code(mine.pushing([wireItem(), wireItem({ gone: true })]))).toEqual([507, 'storage_quota_exceeded']);
    expect(await mine.put(crypto.randomUUID())).toBe(507);
    expect((await mine.push(held, wireItem({ gone: true }))).accepted).toHaveLength(2);
  });

  it('can fail before a request is carried out, or after', async () => {
    const mine = device(server.account());
    const [lost, stored] = [wireItem(), wireItem()];
    server.before = async () => new Response('', { status: 503 });
    expect((await mine.pushing([lost])).status).toBe(503);
    server.before = undefined;
    server.after = async () => { throw new TypeError('lost'); };
    await expect(mine.pushing([stored])).rejects.toThrow('lost');
    server.after = undefined;
    expect(await mine.all()).toEqual([stored]);
  });
});
