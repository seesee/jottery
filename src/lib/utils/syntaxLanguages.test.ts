import { describe, expect, it } from 'vitest';
import { noteTypes, OPTIONAL_LANGUAGES } from './syntaxLanguages';

const names = { plain: 'Plain text', drawing: 'Zeichnung' };

describe('noteTypes', () => {
  it('offers plain text first, then the enabled types and Drawing by name', () => {
    expect(noteTypes(['python', 'markdown', 'no-such-type'], names)).toEqual([
      { id: 'plain', name: 'Plain text' },
      { id: 'markdown', name: 'Markdown' },
      { id: 'python', name: 'Python' },
      { id: 'drawing', name: 'Zeichnung' },
    ]);
  });

  it('offers Drawing whatever is enabled, and once', () => {
    for (const enabled of [undefined, [], ['drawing']]) {
      expect(noteTypes(enabled, names).map(({ id }) => id)).toEqual(['plain', 'drawing']);
    }
  });
});

describe('OPTIONAL_LANGUAGES', () => {
  it('leaves out Drawing, which is always there', () => {
    const ids = OPTIONAL_LANGUAGES.map(({ id }) => id);
    expect(ids).not.toContain('drawing');
    expect(ids).toContain('outliner');
  });
});
