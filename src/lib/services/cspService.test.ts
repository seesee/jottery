import { describe, it, expect, beforeEach, vi } from 'vitest';

async function load() {
  vi.resetModules();
  return await import('./cspService');
}

function policies(): string[] {
  return Array.from(document.head.querySelectorAll('meta[http-equiv="Content-Security-Policy"]'))
    .map(meta => meta.getAttribute('content') as string);
}

describe('restrictConnections', () => {
  beforeEach(() => {
    document.head.querySelectorAll('meta').forEach(meta => meta.remove());
  });

  it('allows this origin and the sync server only', async () => {
    const { restrictConnections } = await load();
    restrictConnections('https://sync.example.com/some/path');
    expect(policies()).toEqual(["connect-src 'self' blob: https://sync.example.com"]);
  });

  it('keeps a non-default port', async () => {
    const { restrictConnections } = await load();
    restrictConnections('http://localhost:3030');
    expect(policies()).toEqual(["connect-src 'self' blob: http://localhost:3030"]);
  });

  it('reports that it is in force', async () => {
    const { restrictConnections, isConnectionRestricted } = await load();
    expect(isConnectionRestricted()).toBe(false);
    restrictConnections('https://sync.example.com');
    expect(isConnectionRestricted()).toBe(true);
  });

  it('adds one policy however often it runs', async () => {
    const { restrictConnections } = await load();
    restrictConnections('https://sync.example.com');
    restrictConnections('https://sync.example.com');
    expect(policies()).toHaveLength(1);
  });

  it('cannot widen a policy already in force', async () => {
    const { restrictConnections } = await load();
    restrictConnections('https://one.example.com');
    restrictConnections('https://two.example.com');
    expect(policies()).toEqual(["connect-src 'self' blob: https://one.example.com"]);
  });

  it.each(['', 'not a url', 'javascript:alert(1)', 'file:///etc/passwd', 'data:text/html,x'])(
    'leaves connections alone for %j, rather than cutting off sync',
    async endpoint => {
      const { restrictConnections, isConnectionRestricted } = await load();
      restrictConnections(endpoint);
      expect(policies()).toEqual([]);
      expect(isConnectionRestricted()).toBe(false);
    }
  );

  it('cannot be used to inject a directive', async () => {
    const { restrictConnections } = await load();
    restrictConnections("https://sync.example.com; script-src 'unsafe-inline'");
    for (const policy of policies()) {
      expect(policy).not.toContain('script-src');
      expect(policy.split(';')).toHaveLength(1);
    }
  });
});

describe('a vault with sync off', () => {
  beforeEach(() => {
    document.head.querySelectorAll('meta').forEach(meta => meta.remove());
    sessionStorage.clear();
  });

  it('can reach this origin and nowhere else', async () => {
    const { restrictConnections, isConnectionRestricted } = await load();
    restrictConnections(null);
    expect(policies()).toEqual(["connect-src 'self' blob:"]);
    expect(isConnectionRestricted()).toBe(true);
  });

  it('knows which servers a reload is needed for', async () => {
    const { restrictConnections, canConnectTo } = await load();
    expect(canConnectTo('https://sync.example.com')).toBe(true);

    restrictConnections(null);

    expect(canConnectTo('https://sync.example.com')).toBe(false);
    expect(canConnectTo(window.location.origin)).toBe(true);
    expect(canConnectTo(`${window.location.origin}/`)).toBe(true);
  });

  it('can still reach the server it was limited to', async () => {
    const { restrictConnections, canConnectTo } = await load();
    restrictConnections('https://sync.example.com/');

    expect(canConnectTo('https://sync.example.com')).toBe(true);
    expect(canConnectTo('https://sync.example.com/path')).toBe(true);
    expect(canConnectTo('https://sync.example.com:8443')).toBe(false);
    expect(canConnectTo('https://other.example.com')).toBe(false);
  });

  it('leaves an address that is not a server to the form that checks it', async () => {
    const { restrictConnections, canConnectTo } = await load();
    restrictConnections(null);
    expect(canConnectTo('not a url')).toBe(true);
    expect(canConnectTo('')).toBe(true);
  });
});

describe('the server a page load is limited to', () => {
  const none = { syncEnabled: false, syncEndpoint: '' };

  it('is none for a vault that has never set up sync', async () => {
    const { serverToAllow } = await load();
    expect(serverToAllow(none, none, null)).toBeNull();
    expect(serverToAllow(null, { syncEnabled: false }, null)).toBeNull();
  });

  it('is the registered server while sync is on', async () => {
    const { serverToAllow } = await load();
    const registered = { syncEnabled: true, syncEndpoint: 'https://sync.example.com' };
    expect(serverToAllow(registered, none, null)).toBe('https://sync.example.com');
  });

  it('is none while sync is switched off, even with a server registered', async () => {
    const { serverToAllow } = await load();
    const switchedOff = { syncEnabled: false, syncEndpoint: 'https://sync.example.com' };
    expect(serverToAllow(switchedOff, switchedOff, null)).toBeNull();
  });

  it('is the server being set up, once the page has reloaded for it', async () => {
    const { serverToAllow } = await load();
    const typedEarlier = { syncEnabled: true, syncEndpoint: 'https://old.example.com' };
    const pending = { endpoint: 'https://new.example.com', mode: 'newUser' as const };
    expect(serverToAllow(none, typedEarlier, pending)).toBe('https://new.example.com');
  });

  it('is the address given at first run, before a device is registered', async () => {
    const { serverToAllow } = await load();
    expect(serverToAllow(none, { syncEnabled: true, syncEndpoint: 'https://sync.example.com' }, null))
      .toBe('https://sync.example.com');
  });

  it('prefers the registered server to one left over from an abandoned setup', async () => {
    const { serverToAllow } = await load();
    const registered = { syncEnabled: true, syncEndpoint: 'https://sync.example.com' };
    const pending = { endpoint: 'https://new.example.com', mode: 'newUser' as const };
    expect(serverToAllow(registered, none, pending)).toBe('https://sync.example.com');
  });
});

describe('a sync setup waiting for a reload', () => {
  beforeEach(() => sessionStorage.clear());

  it('is kept for this tab and handed back once', async () => {
    const { rememberSyncSetup, pendingSyncSetup, clearPendingSyncSetup } = await load();
    expect(pendingSyncSetup()).toBeNull();

    rememberSyncSetup({ endpoint: 'https://sync.example.com', mode: 'existingUser' });
    expect(pendingSyncSetup()).toEqual({ endpoint: 'https://sync.example.com', mode: 'existingUser' });

    clearPendingSyncSetup();
    expect(pendingSyncSetup()).toBeNull();
  });

  it.each(['{', '[]', '{"endpoint":5}', '{"endpoint":"javascript:alert(1)","mode":"newUser"}', '{"endpoint":"https://x.example","mode":"admin"}'])(
    'ignores a stored value it did not write: %s',
    async stored => {
      const { pendingSyncSetup } = await load();
      sessionStorage.setItem('jottery-pending-sync-setup', stored);
      expect(pendingSyncSetup()).toBeNull();
    }
  );
});
