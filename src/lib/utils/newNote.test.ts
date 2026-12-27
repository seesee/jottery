import { describe, expect, it } from 'vitest';
import type { DecryptedNote } from '../types';
import { reusableBlank } from './newNote';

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
