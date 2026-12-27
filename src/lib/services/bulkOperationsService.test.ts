import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { get } from 'svelte/store';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { noteRepository } from './noteRepository';
import { addTagsToNotes, removeTagsFromNotes, setColorForNotes } from './bulkOperationsService';
import { notes } from '../stores/appStore';
import type { DecryptedNote } from '../types';

describe('bulk operations', () => {
  let created: DecryptedNote[];

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    created = [];
    for (let i = 0; i < 5; i++) {
      const note = await noteService.createNote(`note ${i}`, ['old']);
      created.push(await noteService.getNote(note.id) as DecryptedNote);
    }
    notes.set(created);
  });

  afterEach(async () => {
    notes.set([]);
    keyManager.clearMasterKey();
    vi.restoreAllMocks();
    await cleanupTestDB();
  });

  /** How many times the store changes while `run` does */
  async function storeUpdates(run: () => Promise<void>): Promise<number> {
    let count = -1; // Subscribing reports the current value once
    const stop = notes.subscribe(() => { count++; });
    await run();
    stop();
    return count;
  }

  const ids = () => created.map(note => note.id);

  it('updates the store once however many notes are selected', async () => {
    // Each update re-runs search and sorting over the whole vault
    expect(await storeUpdates(() => addTagsToNotes(ids(), ['new']))).toBe(1);
    expect(await storeUpdates(() => removeTagsFromNotes(ids(), ['new']))).toBe(1);
  });

  it('still gives every note its tags', async () => {
    await addTagsToNotes(ids(), ['new']);

    expect(get(notes).every(note => note.tags.includes('new'))).toBe(true);
  });

  it('leaves the store with each note as it is stored', async () => {
    // An editor opened on a copy with the old hash would have its first save refused
    const hashes = async () => (await Promise.all(ids().map(id => noteRepository.getById(id)))).map(n => n?.contentHash);
    for (const change of [
      () => addTagsToNotes(ids(), ['new']),
      () => removeTagsFromNotes(ids(), ['old']),
      () => setColorForNotes(ids(), 'red'),
    ]) {
      await change();
      expect(get(notes).map(note => note.contentHash)).toEqual(await hashes());
    }
    expect(get(notes)[0]).toMatchObject({ content: 'note 0', tags: ['new'], color: 'red' });
  });

  it('treats a tag that differs only in case as one the note already has', async () => {
    const updateNote = vi.spyOn(noteService, 'updateNote');

    await addTagsToNotes(ids(), ['OLD', 'New', 'new']);

    expect(get(notes).every(note => JSON.stringify(note.tags) === JSON.stringify(['old', 'New']))).toBe(true);
    expect(updateNote).toHaveBeenCalledTimes(created.length);
  });

  it('changes nothing when every tag is already there in another case', async () => {
    const updateNote = vi.spyOn(noteService, 'updateNote');

    await addTagsToNotes(ids(), ['Old', ' OLD ']);

    expect(updateNote).not.toHaveBeenCalled();
    expect(get(notes).every(note => JSON.stringify(note.tags) === JSON.stringify(['old']))).toBe(true);
  });

  it('skips a read-only note rather than stopping partway', async () => {
    await noteRepository.archive(created[0].id);
    notes.set(created.map((note, i) => (i === 0 ? { ...note, archived: true } : note)));

    await addTagsToNotes(ids(), ['new']);

    const after = get(notes);
    expect(after[0].tags).not.toContain('new');
    expect(after[1].tags).toContain('new');
  });
});
