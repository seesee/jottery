import { describe, it, expect } from 'vitest';
import { addTags, hasTag } from './tagList';

describe('addTags', () => {
  it('keeps the case a tag was typed in', () => {
    expect(addTags([], ['Work', 'iOS'])).toEqual(['Work', 'iOS']);
  });

  it('treats tags that differ only in case as the same tag', () => {
    expect(addTags(['Work'], ['work'])).toEqual(['Work']);
    expect(addTags(['work'], ['WORK', 'Work'])).toEqual(['work']);
  });

  it('adds only the first of two new tags that differ in case', () => {
    expect(addTags(['home'], ['Urgent', 'urgent', 'URGENT'])).toEqual(['home', 'Urgent']);
  });

  it('compares accented letters however they are encoded', () => {
    expect(addTags(['Café'], ['café'])).toEqual(['Café']);
  });

  it('still tells different tags apart', () => {
    expect(addTags(['work'], ['works', 'wor', 'café', 'cafe'])).toEqual(['work', 'works', 'wor', 'café', 'cafe']);
  });

  it('trims, and ignores empty tags', () => {
    expect(addTags(['a'], ['  b  ', '', '   '])).toEqual(['a', 'b']);
  });

  it('returns the same array when nothing was added, so callers can tell', () => {
    const tags = ['Work'];
    expect(addTags(tags, ['work', ' WORK '])).toBe(tags);
  });
});

describe('hasTag', () => {
  it('ignores case', () => {
    expect(hasTag(['Work'], 'wORK')).toBe(true);
    expect(hasTag(['Work'], 'Home')).toBe(false);
  });
});
