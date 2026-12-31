import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ACCEPTANCE_CASES, device, KEY_CASES, wireItem, type TestAccount } from './sealedAcceptance';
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

  it.each(Object.entries(KEY_CASES))('%s', async (_name, run) => {
    const accounts = new Map<unknown, TestAccount>();
    const account = async () => {
      const made = server.newAccount();
      const mine = device(made);
      accounts.set(mine, made);
      return mine;
    };
    await run({
      account,
      accountWhereOff: () => { server.isSealedSyncOff = true; return account(); },
      makeLegacy: async mine => { server.vaultOf(accounts.get(mine)!).state = 'legacy'; },
      empty: async mine => server.empty(accounts.get(mine)!),
    });
  });

  it('takes no first key while a move is recorded, but a new wrapping', async () => {
    const [empty, ready] = [server.newAccount(), server.account()];
    for (const each of [empty, ready]) server.vaultOf(each).move = { device: 'other', startedAt: 'then', lastActivity: 'then', mine: false };
    expect(await device(empty).code(device(empty).puttingKey({ replace: false }))).toEqual([409, 'move_in_progress']);
    await device(ready).putKey({ replace: true });
  });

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
