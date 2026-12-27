import { describe, it, expect, beforeEach, vi } from 'vitest';
import { isLocked, isLocking } from '../stores/appStore';
import { flushBeforeSync, flushPendingSave, registerPendingSave, tellOnceUnlocked } from './pendingSave';
import { toast } from './toast.svelte';

describe('registerPendingSave', () => {
  it('a sync saves only the text, as saving a drawing ends the stroke being drawn', async () => {
    isLocked.set(false);
    isLocking.set(false);
    const [save, saveText] = [vi.fn(async () => {}), vi.fn(async () => {})];
    const unregister = registerPendingSave(save, saveText);

    await flushBeforeSync();
    expect([save, saveText].map(fn => fn.mock.calls.length)).toEqual([0, 1]);

    await flushPendingSave();
    expect([save, saveText].map(fn => fn.mock.calls.length)).toEqual([1, 1]);

    unregister();
    await flushBeforeSync();
    await flushPendingSave();
    expect([save, saveText].map(fn => fn.mock.calls.length)).toEqual([1, 1]);
  });
});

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

  it('waits while the page is hidden', () => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    tellOnceUnlocked('kept');
    expect(toast.error).not.toHaveBeenCalled();

    visibility.mockReturnValue('visible');
    document.dispatchEvent(new Event('visibilitychange'));
    expect(toast.error).toHaveBeenCalledExactlyOnceWith('kept');
  });

  it('keeps every message, each once', () => {
    const info = vi.spyOn(toast, 'info').mockImplementation(() => {});
    isLocked.set(true);
    tellOnceUnlocked('lost');
    tellOnceUnlocked('lost');
    tellOnceUnlocked('kept', 'info');
    isLocked.set(false);
    expect(toast.error).toHaveBeenCalledExactlyOnceWith('lost');
    expect(info).toHaveBeenCalledExactlyOnceWith('kept');
  });
});
