import { afterEach, describe, it, expect, vi } from 'vitest';
import { get } from 'svelte/store';
import { notes, remoteNoteUpdate } from './appStore';
import { clearDecryptedState, reloadNotes, reloadNotesAfterConflict } from './storeHelpers';
import { ApplicationLockedError } from '../errors';
import { noteService } from '../services/noteService';
import { searchService } from '../services/searchService';
import { toast } from '../utils/toast.svelte';
import type { DecryptedNote } from '../types';

describe('clearDecryptedState', () => {
  // A toast can name an attachment, and would still be there after a quick unlock
  it('takes down every toast', () => {
    toast.error('Not synced: plan.png');
    toast.info('Something to do', { label: 'Do it', onClick: () => undefined });

    clearDecryptedState();

    expect(toast.items).toEqual([]);
  });
});

describe('reloading the notes', () => {
  const note = { id: 'a', content: 'text', tags: [] } as unknown as DecryptedNote;

  afterEach(() => {
    vi.restoreAllMocks();
    notes.set([]);
    remoteNoteUpdate.set(null);
  });

  it('puts them in the store and in search', async () => {
    const load = vi.spyOn(noteService, 'getNotesForList').mockResolvedValue([note]);
    const index = vi.spyOn(searchService, 'indexNotes').mockImplementation(() => undefined);

    expect(await reloadNotes('alpha')).toBe(true);

    expect(load).toHaveBeenCalledWith('alpha');
    expect(get(notes)).toEqual([note]);
    expect(index).toHaveBeenCalledWith([note]);
  });

  it('does nothing if the app locks meanwhile, as unlocking loads them', async () => {
    vi.spyOn(noteService, 'getNotesForList').mockRejectedValue(new ApplicationLockedError());

    expect(await reloadNotes('recent')).toBe(false);

    expect(get(notes)).toEqual([]);
  });

  it('passes on any other failure', async () => {
    vi.spyOn(noteService, 'getNotesForList').mockRejectedValue(new Error('storage'));

    await expect(reloadNotes('recent')).rejects.toThrow('storage');
  });

  it('after a conflict, tells the editor', async () => {
    vi.spyOn(noteService, 'getNotesForList').mockResolvedValue([note]);

    await reloadNotesAfterConflict('a', 'recent');

    expect(get(remoteNoteUpdate)).toEqual({ ids: ['a'], resolved: true });
  });

  it('after a conflict, says nothing to the editor if the app has locked', async () => {
    vi.spyOn(noteService, 'getNotesForList').mockRejectedValue(new ApplicationLockedError());

    await reloadNotesAfterConflict('a', 'recent');

    expect(get(remoteNoteUpdate)).toBeNull();
  });
});
