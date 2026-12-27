import { get } from 'svelte/store';
import { isLocked, isLocking } from '../stores/appStore';
import { toast } from './toast.svelte';
import { translate } from './translate';

/**
 * Lets anything about to leave the page ask the editor to save what it's holding.
 * The editor debounces saves by a second, so closing, reloading or locking inside
 * that second would otherwise lose the last edit.
 */
type Flush = () => Promise<void>;

let flush: Flush | null = null;

/** @returns A function that removes the registration */
export function registerPendingSave(save: Flush): () => void {
  flush = save;
  return () => {
    if (flush === save) {
      flush = null;
    }
  };
}

export async function flushPendingSave(): Promise<void> {
  await flush?.();
}

type Kind = 'error' | 'info';

/** Messages by their text, so that each is shown once */
const untold = new Map<string, Kind>();

const canBeSeen = () =>
  !get(isLocked) && !get(isLocking) && (typeof document === 'undefined' || document.visibilityState !== 'hidden');

/**
 * Say what became of the user's work when it isn't where they'd expect: now, or as soon as
 * they can see it. A lock clears every message, and one shown in a hidden tab is gone by
 * the time they come back.
 */
export function tellOnceUnlocked(message: string, kind: Kind = 'error'): void {
  untold.set(message, kind);
  tell();
}

function tell(): void {
  if (!canBeSeen()) return;
  for (const [message, kind] of untold) toast[kind](message);
  untold.clear();
}

isLocked.subscribe(tell);
if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', tell);
}

/** How long a vault stays open for a last save, which needs no network */
export const FINAL_SAVE_LIMIT_MS = 30_000;

/**
 * Save before a lock, which nothing may prevent. A failed save is for whoever holds the
 * work to report. One that isn't done in time is reported here, as the lock ends it.
 */
export async function flushBeforeLock(): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<'late'>(resolve => {
    timer = setTimeout(() => resolve('late'), FINAL_SAVE_LIMIT_MS);
  });
  try {
    if (await Promise.race([flushPendingSave(), limit]) === 'late') {
      tellOnceUnlocked(translate('editor.saveFailed'));
    }
  } catch (error) {
    console.error('[Lock] Error during pre-lock save:', error);
  } finally {
    clearTimeout(timer);
  }
}
