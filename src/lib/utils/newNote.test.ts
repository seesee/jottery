import { afterEach, describe, expect, it, vi } from 'vitest';
import { noteService } from '../services/noteService';
import type { DecryptedNote } from '../types';
import { blankToReuse, reusableBlank } from './newNote';

const note = (id: string, changes: Partial<DecryptedNote> = {}) => ({
  id, content: '', tags: [], attachments: [], deleted: false, locked: false, archived: false,
  syntaxLanguage: 'markdown', ...changes,
}) as unknown as DecryptedNote;

const drawing = (id: string, changes: Partial<DecryptedNote> = {}) =>
  note(id, { syntaxLanguage: 'drawing', ...changes });

describe('reusableBlank', () => {
  it('finds the first blank note', () => {
    const notes = [note('text', { content: 'x' }), note('blank', { content: ' \n' }), note('later')];
    expect(reusableBlank(notes, 'note')?.id).toBe('blank');
  });

  it('takes a blank note of any type but a drawing for a new note', () => {
    expect(reusableBlank([drawing('d'), note('o', { syntaxLanguage: 'outliner' })], 'note')?.id).toBe('o');
    expect(reusableBlank([drawing('d')], 'note')).toBeUndefined();
    expect(reusableBlank([note('old', { syntaxLanguage: undefined })], 'note')?.id).toBe('old');
  });

  it('takes only a blank drawing for a new drawing', () => {
    expect(reusableBlank([note('n'), drawing('d')], 'drawing')?.id).toBe('d');
    expect(reusableBlank([note('n')], 'drawing')).toBeUndefined();
  });

  it.each(['note', 'drawing'] as const)('leaves alone a %s that is deleted, tagged or has content', kind => {
    const syntaxLanguage = kind === 'drawing' ? 'drawing' : 'markdown';
    expect(reusableBlank([
      note('deleted', { syntaxLanguage, deleted: true }),
      note('tagged', { syntaxLanguage, tags: ['work'] }),
      note('used', { syntaxLanguage, content: 'x' }),
    ], kind)).toBeUndefined();
  });

  it('leaves alone a drawing that could not be drawn on', () => {
    expect(reusableBlank([drawing('l', { locked: true }), drawing('a', { archived: true })], 'drawing')).toBeUndefined();
  });
});

describe('blankToReuse', () => {
  /** What is stored, whatever the list still says */
  const store = (...stored: DecryptedNote[]) =>
    vi.spyOn(noteService, 'getNote').mockImplementation(async id => stored.find(note => note.id === id) ?? null);

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('gives the note as stored, and writes nothing', async () => {
    const updateNote = vi.spyOn(noteService, 'updateNote');
    const stored = note('blank', { pinned: true });
    store(stored);
    expect(await blankToReuse([note('blank')], 'note')).toBe(stored);
    expect(updateNote).not.toHaveBeenCalled();
  });

  it.each(['note', 'drawing'] as const)('a note that stopped being blank is not reused: %s', async kind => {
    const syntaxLanguage = kind === 'drawing' ? 'drawing' : 'markdown';
    const blank = note('blank', { syntaxLanguage });
    for (const change of [{ content: 'typed elsewhere' }, { tags: ['work'] }, { deleted: true }]) {
      store({ ...blank, ...change });
      expect(await blankToReuse([blank], kind)).toBeUndefined();
    }
  });

  it('a drawing that was locked, archived or made something else is not reused', async () => {
    for (const change of [{ locked: true }, { archived: true }, { syntaxLanguage: 'markdown' }]) {
      store(drawing('blank', change));
      expect(await blankToReuse([drawing('blank')], 'drawing')).toBeUndefined();
    }
  });

  it('a note that has gone is not reused, but the next blank one is', async () => {
    store(note('second'));
    expect((await blankToReuse([note('first'), note('second')], 'note'))?.id).toBe('second');
  });
});
