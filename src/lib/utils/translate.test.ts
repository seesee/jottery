import { describe, it, expect } from 'vitest';
import { translate } from './translate';

describe('translate before i18n is initialised', () => {
  it('reads the primary locale', () => {
    expect(translate('markdownPreview.noteNotFound')).toBe('Note not found');
  });

  it('fills in values', () => {
    expect(translate('markdownPreview.noteNotFoundTitle', { ref: 'Plans' })).toBe('Note not found: Plans');
  });

  it('gives the key back for one that does not exist', () => {
    expect(translate('no.such.key')).toBe('no.such.key');
  });
});
