/**
 * Narrows where the app can connect, once the vault is open.
 *
 * The static policy has to allow any https host, because the sync server is
 * configured by the user. That would also let injected script post the decrypted
 * vault anywhere. Adding a second policy tightens the first, since a request must
 * pass both. A vault with sync on is limited to its server; a vault with sync off
 * has no reason to connect anywhere but the site it was opened from.
 *
 * Policies can only ever tighten, so this can't be undone without a page load.
 * Anything that changes the server must reload the page: see canConnectTo.
 */

let restricted = false;
let allowedOrigin: string | null = null;

/** The origin to allow, or null if the endpoint isn't a usable server address. */
function originOf(endpoint: string): string | null {
  try {
    const url = new URL(endpoint);
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.origin : null;
  } catch {
    return null;
  }
}

/**
 * Limit connections for this page load: to this origin and the given sync server,
 * or to this origin alone when there is no server (sync is off).
 */
export function restrictConnections(endpoint: string | null): void {
  if (restricted) return;

  // An address that can't be read is left alone, rather than cutting off sync
  const origin = endpoint === null ? null : originOf(endpoint);
  if (endpoint !== null && !origin) return;

  const meta = document.createElement('meta');
  meta.httpEquiv = 'Content-Security-Policy';
  meta.content = origin ? `connect-src 'self' blob: ${origin}` : "connect-src 'self' blob:";
  document.head.appendChild(meta);
  restricted = true;
  allowedOrigin = origin;
}

/** True if connections are limited for this page load, so a new server needs a reload. */
export function isConnectionRestricted(): boolean {
  return restricted;
}

/**
 * False if this server can't be reached until the page reloads. An address that
 * isn't a server is left for the form that checks it to refuse.
 */
export function canConnectTo(endpoint: string): boolean {
  if (!restricted) return true;

  const origin = originOf(endpoint);
  return !origin || origin === window.location.origin || origin === allowedOrigin;
}

/** The parts of the sync records that decide which server a vault uses */
interface SyncChoice {
  syncEnabled?: boolean;
  syncEndpoint?: string;
}

/**
 * The server to allow for this page load, or null for none.
 *
 * A registered server counts only while sync is switched on. Then comes a server
 * the user was setting up when the page reloaded for it, then one typed at first
 * run and not yet registered.
 */
export function serverToAllow(
  metadata: SyncChoice | null | undefined,
  settings: SyncChoice | null | undefined,
  pending: PendingSyncSetup | null
): string | null {
  if (metadata?.syncEnabled && metadata.syncEndpoint) return metadata.syncEndpoint;
  if (pending) return pending.endpoint;
  if (settings?.syncEnabled && settings.syncEndpoint) return settings.syncEndpoint;
  return null;
}

// ============================================================================
// Carrying a sync setup across the reload that lets it reach its server
// ============================================================================

const PENDING_SETUP_KEY = 'jottery-pending-sync-setup';
const SETUP_MODES = ['select', 'newUser', 'existingUser'] as const;

/** Where the user had got to in the sync setup form. No passwords: they are typed again. */
export interface PendingSyncSetup {
  endpoint: string;
  mode: (typeof SETUP_MODES)[number];
}

/** Keep the setup for this tab, so that it can go on after a reload */
export function rememberSyncSetup(setup: PendingSyncSetup): void {
  try {
    sessionStorage.setItem(PENDING_SETUP_KEY, JSON.stringify(setup));
  } catch {
    // Without session storage the user types the address again after the reload
  }
}

/** The setup that was under way before the page reloaded, if any */
export function pendingSyncSetup(): PendingSyncSetup | null {
  try {
    const stored = JSON.parse(sessionStorage.getItem(PENDING_SETUP_KEY) ?? 'null');
    if (
      stored && typeof stored.endpoint === 'string' && originOf(stored.endpoint) &&
      SETUP_MODES.includes(stored.mode)
    ) {
      return { endpoint: stored.endpoint, mode: stored.mode };
    }
  } catch {
    // Unreadable, so there is nothing to go on with
  }
  return null;
}

export function clearPendingSyncSetup(): void {
  try {
    sessionStorage.removeItem(PENDING_SETUP_KEY);
  } catch {
    // Nothing was stored
  }
}

/** Reload so that this server can be reached, and pick the setup up again after unlock */
export function reloadToReach(setup: PendingSyncSetup): void {
  rememberSyncSetup(setup);
  window.location.reload();
}
