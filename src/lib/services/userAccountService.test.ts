import { describe, it, expect, beforeAll, afterAll, afterEach, vi } from 'vitest';
import { http, HttpResponse, delay } from 'msw';
import { setupServer } from 'msw/node';
import { AccountRequestError, userAccountService } from './userAccountService';

const ENDPOINT = 'https://sync.example.com';
const api = (path: string) => `${ENDPOINT}/api/v1${path}`;
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: 'error' }));
afterEach(() => {
  server.resetHandlers();
  vi.useRealTimers();
});
afterAll(() => server.close());

/** Records the session each request carried */
function withSession(seen: string[]) {
  return ({ request }: { request: Request }) => {
    seen.push(request.headers.get('Authorization') ?? '');
  };
}

describe('login', () => {
  it('returns the session', async () => {
    let sent: unknown;
    server.use(http.post(api('/user/login'), async ({ request }) => {
      sent = await request.json();
      return HttpResponse.json({ sessionId: 's1', user: { email: 'a@example.com', isAdmin: false } });
    }));

    const session = await userAccountService.login(ENDPOINT, 'a@example.com', 'secret');

    expect(session).toEqual({ sessionId: 's1', email: 'a@example.com', isAdmin: false });
    expect(sent).toEqual({ email: 'a@example.com', password: 'secret' });
  });

  it('does not double the slash of an address typed with one', async () => {
    server.use(http.post(api('/user/login'), () =>
      HttpResponse.json({ sessionId: 's1', user: { email: 'a@example.com', isAdmin: false } })));

    await expect(userAccountService.login(`${ENDPOINT}/`, 'a@example.com', 'secret')).resolves.toBeTruthy();
  });

  it('passes on what the server said was wrong', async () => {
    server.use(http.post(api('/user/login'), () => HttpResponse.json({ error: 'Invalid credentials' }, { status: 401 })));

    const error = await userAccountService.login(ENDPOINT, 'a@example.com', 'wrong').catch(e => e);

    expect(error).toBeInstanceOf(AccountRequestError);
    expect(error.status).toBe(401);
    expect(error.serverMessage).toBe('Invalid credentials');
  });

  it('has no server message when the body is not JSON, so the caller uses its own', async () => {
    server.use(http.post(api('/user/login'), () => new HttpResponse('<html>Bad gateway</html>', { status: 502 })));

    const error = await userAccountService.login(ENDPOINT, 'a@example.com', 'secret').catch(e => e);

    expect(error.status).toBe(502);
    expect(error.serverMessage ?? '').not.toContain('<html>');
  });

  it('gives up on a server that never answers', async () => {
    vi.useFakeTimers();
    server.use(http.post(api('/user/login'), async () => {
      await delay('infinite');
      return HttpResponse.json({});
    }));

    const attempt = userAccountService.login(ENDPOINT, 'a@example.com', 'secret').catch(e => e);
    await vi.advanceTimersByTimeAsync(30_000);

    expect(String(await attempt)).toMatch(/timed out|abort/i);
  });
});

describe('logout', () => {
  it('ends the session on the server', async () => {
    const seen: string[] = [];
    server.use(http.post(api('/user/logout'), info => {
      withSession(seen)(info);
      return HttpResponse.json({});
    }));

    await userAccountService.logout(ENDPOINT, 's1');

    expect(seen).toEqual(['Bearer s1']);
  });

  it('never throws, because the caller is closing', async () => {
    server.use(http.post(api('/user/logout'), () => HttpResponse.error()));
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});

    await expect(userAccountService.logout(ENDPOINT, 's1')).resolves.toBeUndefined();

    warn.mockRestore();
  });
});

describe('account', () => {
  it('reads the account with the session', async () => {
    const seen: string[] = [];
    server.use(http.get(api('/user/account'), info => {
      withSession(seen)(info);
      return HttpResponse.json({ noteCount: 3 });
    }));

    expect(await userAccountService.getAccount(ENDPOINT, 's1')).toEqual({ noteCount: 3 });
    expect(seen).toEqual(['Bearer s1']);
  });

  it('deletes the account\'s notes with the session', async () => {
    const seen: string[] = [];
    server.use(http.delete(api('/user/notes'), info => {
      withSession(seen)(info);
      return HttpResponse.json({});
    }));

    await userAccountService.deleteAllNotes(`${ENDPOINT}/`, 's1');

    expect(seen).toEqual(['Bearer s1']);
  });

  it('names the generation of a sealed account as it deletes, and nothing for any other', async () => {
    const seen: [string | null, string][] = [];
    server.use(http.delete(api('/user/notes'), async ({ request }) => {
      seen.push([request.headers.get('Content-Type'), await request.text()]);
      return new HttpResponse(null, { status: 204 });
    }));

    await userAccountService.deleteAllNotes(ENDPOINT, 's1');
    await userAccountService.deleteAllNotes(ENDPOINT, 's1', 4);

    expect(seen).toEqual([[null, ''], ['application/json', '{"atLeastGeneration":4}']]);
  });

  it('says so when the delete is refused', async () => {
    server.use(http.delete(api('/user/notes'), () => HttpResponse.json({ error: 'Session expired' }, { status: 401 })));

    await expect(userAccountService.deleteAllNotes(ENDPOINT, 'old')).rejects.toMatchObject({ status: 401 });
  });
});

describe('inbox token', () => {
  it('reports whether there is one', async () => {
    server.use(http.get(api('/user/inbox-token/status'), () => HttpResponse.json({ hasToken: true })));
    expect(await userAccountService.hasInboxToken(ENDPOINT, 's1')).toBe(true);

    server.use(http.get(api('/user/inbox-token/status'), () => HttpResponse.json({ hasToken: false })));
    expect(await userAccountService.hasInboxToken(ENDPOINT, 's1')).toBe(false);
  });

  it('creates one and returns it', async () => {
    server.use(http.post(api('/user/inbox-token'), () => HttpResponse.json({ token: 'tok' })));
    expect(await userAccountService.createInboxToken(ENDPOINT, 's1')).toBe('tok');
  });

  it('revokes it', async () => {
    const seen: string[] = [];
    server.use(http.delete(api('/user/inbox-token'), info => {
      withSession(seen)(info);
      return HttpResponse.json({});
    }));

    await userAccountService.revokeInboxToken(ENDPOINT, 's1');

    expect(seen).toEqual(['Bearer s1']);
  });

  it('fails loudly when the server refuses', async () => {
    server.use(http.post(api('/user/inbox-token'), () => new HttpResponse(null, { status: 500 })));
    await expect(userAccountService.createInboxToken(ENDPOINT, 's1')).rejects.toBeInstanceOf(AccountRequestError);
  });
});

describe('offersSync', () => {
  it('counts any answer but not-found, since 401 means the endpoint is there', async () => {
    server.use(http.head(api('/sync/status'), () => new HttpResponse(null, { status: 401 })));
    expect(await userAccountService.offersSync(ENDPOINT)).toBe(true);

    server.use(http.head(api('/sync/status'), () => new HttpResponse(null, { status: 404 })));
    expect(await userAccountService.offersSync(ENDPOINT)).toBe(false);
  });

  it('is false when nothing answers', async () => {
    server.use(http.head(api('/sync/status'), () => HttpResponse.error()));
    expect(await userAccountService.offersSync(ENDPOINT)).toBe(false);
  });
});
