/** What a device that is being connected finds out about the account, before anything is stored */
import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { oldWorld, quickPasswords } from '../../test/movingVault';
import { oldVault, USER, wrappedFor } from '../../test/oldVault';
import { OTHER_PASSWORD, PASSWORD } from '../../test/secrets';
import { closeVault, joinAccount } from '../../test/sealedVault';
import { AccountKeyUnreadableError } from '../errors';
import { keyManager } from './keyManager';
import { prepareOwnVault, wayIn } from './sealedConnect';
import { syncRepository } from './syncRepository';

beforeEach(() => {
  quickPasswords();
  for (const level of ['log', 'warn'] as const) vi.spyOn(console, level).mockImplementation(() => {});
});
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
});

describe('the way into the account', () => {
  it('is the key of a sealed account, also on a first screen, where no vault is open yet', async () => {
    const { server, account } = await oldVault();
    keyManager.clearMasterKey();
    expect(await wayIn(account.endpoint, account.apiKey, USER, PASSWORD)).toBe('syncKey');
    expect(server.requests.map(({ method, path }) => `${method} ${path}`)).toEqual(['GET /api/v2/vault']);
  });

  it('is refused with the wrong password, by the error that the screens have a text for', async () => {
    const { account } = await oldVault();
    await expect(wayIn(account.endpoint, account.apiKey, USER, OTHER_PASSWORD)).rejects.toBeInstanceOf(AccountKeyUnreadableError);
  });

  it('is refused if the server wrapped the key for another account', async () => {
    const { account } = await oldVault();
    await expect(wayIn(account.endpoint, account.apiKey, 'somebody else', PASSWORD)).rejects.toBeInstanceOf(AccountKeyUnreadableError);
  });

  it.each([
    { says: 'an account from before, which shares its master key', state: 'legacy', sealedSync: true, way: 'masterKey' },
    { says: 'an empty account on a server that offers sealed sync', state: 'empty', sealedSync: true, way: 'firstKey' },
    { says: 'an empty account on a server that doesn\'t', state: 'empty', sealedSync: false, way: 'masterKey' },
  ])('is $way for $says', async ({ state, sealedSync, way }) => {
    const { server, account } = await oldWorld();
    server.old = undefined;
    Object.assign(server.vaultOf(account), { state });
    vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => Response.json({ ...await (await server.fetch(url, init)).json(), sealedSync }));
    expect(await wayIn(account.endpoint, account.apiKey, USER, PASSWORD)).toBe(way);
  });

  it.each([
    ['a server from before sealed sync', async () => new Response('', { status: 404 })],
    ['a server that can\'t be reached', async () => { throw new TypeError('offline'); }],
  ])('is the one of today\'s app with %s', async (_, fetch) => {
    const { account } = await oldVault();
    vi.stubGlobal('fetch', fetch);
    expect(await wayIn(account.endpoint, account.apiKey, USER, PASSWORD)).toBe('masterKey');
  });
});

describe('a vault of its own', () => {
  it('keeps the master key of a device that has notes already, and forgets the account from before', async () => {
    const { account } = await oldVault();
    await joinAccount(account);
    const before = keyManager.getMasterKey()!.keyBytes.slice();
    await prepareOwnVault(OTHER_PASSWORD);
    expect(keyManager.getMasterKey()!.keyBytes).toEqual(before);
    expect(await syncRepository.isJoined()).toBe(false);
  });

  it('is opened again if an earlier try left it behind', async () => {
    await oldVault();
    const before = keyManager.getMasterKey()!.keyBytes.slice();
    keyManager.clearMasterKey();
    await prepareOwnVault(PASSWORD);
    expect(keyManager.getMasterKey()!.keyBytes).toEqual(before);
  });
});
