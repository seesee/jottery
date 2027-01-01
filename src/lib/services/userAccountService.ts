/**
 * Account requests made with a signed-in session rather than a device key:
 * usage and quota, deleting the account's notes on the server, and the inbox token.
 *
 * These were made from the settings components directly, each with its own URL
 * building and no timeout. Here they share the sync client's timeout and its
 * handling of a trailing slash in the server address.
 */

import { fetchWithTimeout, normalizeEndpoint } from './syncClient';

export interface UserSession {
  sessionId: string;
  email: string;
  isAdmin: boolean;
}

/** A request the server answered with a failure */
export class AccountRequestError extends Error {
  constructor(
    public readonly status: number,
    /** What the server said went wrong, if it said anything. Not translated. */
    public readonly serverMessage?: string
  ) {
    super(serverMessage || `Request failed with status ${status}`);
    this.name = 'AccountRequestError';
  }
}

function api(endpoint: string, path: string): string {
  return `${normalizeEndpoint(endpoint)}/api/v1${path}`;
}

function bearer(sessionId: string): Record<string, string> {
  return { Authorization: `Bearer ${sessionId}` };
}

async function failure(response: Response): Promise<AccountRequestError> {
  let message: string | undefined;
  try {
    const body = await response.json();
    if (typeof body?.error === 'string' && body.error) message = body.error;
  } catch {
    // Not JSON: the status text is all there is
  }
  return new AccountRequestError(response.status, message || response.statusText || undefined);
}

/** Sign in to the account. The session lasts until logout, or about a day. */
export async function login(endpoint: string, email: string, password: string): Promise<UserSession> {
  const response = await fetchWithTimeout(api(endpoint, '/user/login'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ email, password }),
  });
  if (!response.ok) throw await failure(response);

  const data = await response.json();
  return { sessionId: data.sessionId, email: data.user.email, isAdmin: data.user.isAdmin };
}

/**
 * End the session on the server. Never throws: the caller is on the way out, and
 * a session that couldn't be ended expires by itself.
 */
export async function logout(endpoint: string, sessionId: string): Promise<void> {
  try {
    await fetchWithTimeout(api(endpoint, '/user/logout'), {
      method: 'POST',
      headers: bearer(sessionId),
      // Lets the request finish if the page is closing
      keepalive: true,
    });
  } catch (error) {
    console.warn('[UserAccount] Could not end the account session:', error);
  }
}

/** Usage, quota and device details for the signed-in account */
export async function getAccount<T = unknown>(endpoint: string, sessionId: string): Promise<T> {
  const response = await fetchWithTimeout(api(endpoint, '/user/account'), { headers: bearer(sessionId) });
  if (!response.ok) throw await failure(response);
  return response.json();
}

/**
 * Delete every note the account has on the server. Local notes are untouched.
 * @param atLeastGeneration - Of a sealed account, the highest that this device has seen: the account
 *   ends above it, or this device would go on refusing a server that was put back to an old backup
 */
export async function deleteAllNotes(endpoint: string, sessionId: string, atLeastGeneration?: number): Promise<void> {
  const response = await fetchWithTimeout(api(endpoint, '/user/notes'), {
    method: 'DELETE',
    headers: { ...bearer(sessionId), ...(atLeastGeneration !== undefined && { 'Content-Type': 'application/json' }) },
    ...(atLeastGeneration !== undefined && { body: JSON.stringify({ atLeastGeneration }) }),
  });
  if (!response.ok) throw await failure(response);
}

/** Whether the account has an inbox token */
export async function hasInboxToken(endpoint: string, sessionId: string): Promise<boolean> {
  const response = await fetchWithTimeout(api(endpoint, '/user/inbox-token/status'), { headers: bearer(sessionId) });
  if (!response.ok) throw await failure(response);
  return (await response.json()).hasToken === true;
}

/** Make a new inbox token, replacing any other. It is shown once and can't be read again. */
export async function createInboxToken(endpoint: string, sessionId: string): Promise<string> {
  const response = await fetchWithTimeout(api(endpoint, '/user/inbox-token'), {
    method: 'POST',
    headers: bearer(sessionId),
  });
  if (!response.ok) throw await failure(response);
  return (await response.json()).token;
}

export async function revokeInboxToken(endpoint: string, sessionId: string): Promise<void> {
  const response = await fetchWithTimeout(api(endpoint, '/user/inbox-token'), {
    method: 'DELETE',
    headers: bearer(sessionId),
  });
  if (!response.ok) throw await failure(response);
}

/**
 * Whether this address answers as a sync server. Anything but "not found" counts:
 * a 401 means the endpoint is there and wants a key.
 */
export async function offersSync(endpoint: string): Promise<boolean> {
  try {
    const response = await fetchWithTimeout(api(endpoint, '/sync/status'), { method: 'HEAD' });
    return response.status !== 404;
  } catch {
    return false;
  }
}

export const userAccountService = {
  login,
  logout,
  getAccount,
  deleteAllNotes,
  hasInboxToken,
  createInboxToken,
  revokeInboxToken,
  offersSync,
};
