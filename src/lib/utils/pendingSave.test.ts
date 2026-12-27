import { describe, it, expect, beforeEach, vi } from 'vitest';
import { isLocked, isLocking } from '../stores/appStore';
import { tellOnceUnlocked } from './pendingSave';
import { toast } from './toast.svelte';

describe('tellOnceUnlocked', () => {
  beforeEach(() => {
    vi.spyOn(toast, 'error').mockImplementation(() => {});
    vi.mocked(toast.error).mockClear();
    isLocking.set(false);
    isLocked.set(false);
  });

  it('says it at once while the vault is open', () => {
    tellOnceUnlocked('lost');
    expect(toast.error).toHaveBeenCalledExactlyOnceWith('lost');
  });

  it.each([['locked', isLocked], ['locking', isLocking]])('waits while it is %s, as the lock clears every message', (_name, store) => {
    store.set(true);
    tellOnceUnlocked('lost');
    isLocked.set(true);
    isLocking.set(false);
    expect(toast.error).not.toHaveBeenCalled();

    isLocked.set(false);
    expect(toast.error).toHaveBeenCalledExactlyOnceWith('lost');

    isLocked.set(true);
    isLocked.set(false);
    expect(toast.error).toHaveBeenCalledTimes(1);
  });
});
