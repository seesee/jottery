import { get } from 'svelte/store';
import { isLocked, isLocking } from '../stores/appStore';
import { toast } from './toast.svelte';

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

let untold: string | null = null;

/** Say that something was lost: now, or after the next unlock, as a lock clears every message */
export function tellOnceUnlocked(message: string): void {
  if (get(isLocked) || get(isLocking)) {
    untold = message;
  } else {
    toast.error(message);
  }
}

isLocked.subscribe(locked => {
  if (locked || untold === null) return;
  toast.error(untold);
  untold = null;
});
