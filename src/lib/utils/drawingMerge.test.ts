import { describe, expect, it } from 'vitest';
import { mergeDrawingText, mergedAttachmentIds } from './drawingMerge';
import { pageLine, readDrawingNote } from './drawingNote';

/** What docs/drawing-merge-fixture.json can't say with single cases */

const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
/** A page for each number, with a line of text after it that says whose it is */
const note = (pages: readonly number[], side: string) =>
  [side, ...pages.flatMap(n => [pageLine(`Page ${n}`, id(n)), `${side} ${n}`])].join('\n');
const idsOf = (text: string) => readDrawingNote(text).pages.map(page => page.attachmentId);
const textOf = (text: string) => readDrawingNote(text).other.map(line => line.text);

/** Every order of every choice of up to `length` of the pages */
function arrangements(pages: readonly number[], length: number): number[][] {
  if (length === 0) return [[]];
  return [[], ...pages.flatMap(page =>
    arrangements(pages.filter(other => other !== page), length - 1).map(rest => [page, ...rest]))];
}

const ANCESTOR = [1, 2, 3];
const ancestor = note(ANCESTOR, 'Ancestor');
const sides = (added: number) => arrangements([...ANCESTOR, added], 4);
const pairs = sides(4).flatMap(local => sides(5).map(server => [local, server] as const));

describe('mergeDrawingText', () => {
  it('has every new page once, and an old one only if both sides do', () => {
    for (const [local, server] of pairs) {
      const merged = idsOf(mergeDrawingText(note(local, 'Local'), note(server, 'Server'), ancestor, 'all'));
      const expected = [1, 2, 3, 4, 5].filter(page => ANCESTOR.includes(page)
        ? local.includes(page) && server.includes(page)
        : local.includes(page) || server.includes(page));
      expect([...merged].sort(), `${local} / ${server}`).toEqual(expected.map(id));
    }
  });

  it('has every page of either side once without an ancestor', () => {
    for (const [local, server] of pairs) {
      const merged = idsOf(mergeDrawingText(note(local, 'Local'), note(server, 'Server'), null, 'all'));
      expect([...merged].sort()).toEqual([...new Set([...local, ...server])].sort().map(id));
    }
  });

  it('has the local text and the local order of pages', () => {
    for (const [local, server] of pairs) {
      const localText = note(local, 'Local');
      const merged = mergeDrawingText(localText, note(server, 'Server'), ancestor, 'all');
      expect(textOf(merged)).toEqual(textOf(localText));
      const kept = idsOf(merged);
      expect(kept.filter(page => idsOf(localText).includes(page))).toEqual(idsOf(localText).filter(page => kept.includes(page)));
    }
  });

  it('gives the local text to the letter when the server changed nothing', () => {
    const local = `\ufeffOne\r\nTwo\n\r\n  ${pageLine('A', id(1))}  \r\n\rThree\n\n`;
    expect(mergeDrawingText(local, ancestor, ancestor, 'all')).toBe(local);
    expect(mergeDrawingText(local, local, local, 'all')).toBe(local);
    for (const side of sides(4)) {
      expect(mergeDrawingText(note(side, 'Local'), ancestor, ancestor, 'all')).toBe(note(side, 'Local'));
    }
  });

  it('changes nothing when it merges again with the same server side', () => {
    for (const [local, server] of pairs) {
      const serverText = note(server, 'Server');
      const merged = mergeDrawingText(note(local, 'Local'), serverText, ancestor, 'all');
      expect(mergeDrawingText(merged, serverText, ancestor, 'all')).toBe(merged);
    }
  });
});

describe('mergedAttachmentIds', () => {
  it('has the attachment of every page of a merged note, and no other', () => {
    for (const [local, server] of pairs) {
      const [localText, serverText] = [note(local, 'Local'), note(server, 'Server')];
      const merged = mergeDrawingText(localText, serverText, ancestor, 'all');
      const kept = mergedAttachmentIds({
        merged, local: localText, server: serverText,
        localIds: local.map(id), serverIds: server.map(id), drawingIds: 'all',
      });
      expect([...kept].sort()).toEqual([...idsOf(merged)].sort());
    }
  });
});
