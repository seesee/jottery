import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isLocked } from '../stores/appStore';
import { DrawingTooLargeError } from '../../../ink/src';
import { registerPendingSave } from './pendingSave';
import { saveOpenNote } from './saveOpenNote';
import { toast } from './toast.svelte';

describe('saving the open note before something happens to it', () => {
  let stop = () => {};
  beforeEach(() => {
    isLocked.set(false);
    toast.clear();
  });
  afterEach(() => {
    stop();
    isLocked.set(true);
    toast.clear();
    vi.restoreAllMocks();
  });

  it('goes ahead with nothing open, or once it is saved', async () => {
    expect(await saveOpenNote()).toBe(true);
    const save = vi.fn(async () => {});
    stop = registerPendingSave(save);
    expect(await saveOpenNote()).toBe(true);
    expect(save).toHaveBeenCalledTimes(1);
    expect(toast.items).toEqual([]);
  });

  it('says why it does not go ahead', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    stop = registerPendingSave(async () => { throw new DrawingTooLargeError(); });
    expect(await saveOpenNote()).toBe(false);
    expect(toast.items.map(({ type, message }) => [type, message])).toEqual([
      ['error', expect.stringContaining('too large to save')],
    ]);
  });
});
