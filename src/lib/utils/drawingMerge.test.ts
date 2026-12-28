import { describe, expect, it } from 'vitest';
import { mergeDrawingText, mergedAttachmentIds } from './drawingMerge';
import { pageLine, readDrawingNote } from './drawingNote';

/** What docs/drawing-merge-fixture.json can't say with single cases */

const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const note = (pages: readonly number[]) => pages.map(n => pageLine(`Page ${n}`, id(n))).join('\n');
const named = (text: string) => new Set(readDrawingNote(text).pages.map(page => page.attachmentId));

/** Every order of every choice of up to `length` of the pages */
function arrangements(pages: readonly number[], length: number): number[][] {
  if (length === 0) return [[]];
  return [[], ...pages.flatMap(page =>
    arrangements(pages.filter(other => other !== page), length - 1).map(rest => [page, ...rest]))];
}

const ANCESTOR = [1, 2, 3];
const sides = (added: number) => arrangements([...ANCESTOR, added], 4);

describe('mergeDrawingText', () => {
  it('loses no page that a side has, unless the other removed it', () => {
    const lost: string[] = [];
    for (const local of sides(4)) {
      for (const server of sides(5)) {
        const merged = named(mergeDrawingText(note(local), note(server), note(ANCESTOR), 'all'));
        for (const page of new Set([...local, ...server])) {
          const removed = ANCESTOR.includes(page) && !(local.includes(page) && server.includes(page));
          if (!removed && !merged.has(id(page))) lost.push(`${local} / ${server}: ${page}`);
        }
      }
    }
    expect(lost).toEqual([]);
  });

  it('loses no page without an ancestor', () => {
    for (const local of sides(4)) {
      for (const server of sides(5)) {
        const merged = named(mergeDrawingText(note(local), note(server), null, 'all'));
        expect(merged).toEqual(new Set([...local, ...server].map(id)));
      }
    }
  });

  it('gives the other side when one is as the ancestor was', () => {
    for (const side of sides(4)) {
      expect(mergeDrawingText(note(side), note(ANCESTOR), note(ANCESTOR), 'all')).toBe(note(side));
      expect(mergeDrawingText(note(ANCESTOR), note(side), note(ANCESTOR), 'all')).toBe(note(side));
    }
  });

  it('gives the local text to the letter when the server has no other drawing', () => {
    const local = `\ufeffOne\r\nTwo\n\r\n  ${note([1])}  \r\n\rThree\n\n`;
    const server = `One\nServer\n${note([1])}\nMore`;
    expect(mergeDrawingText(local, server, null, new Set([id(1)]))).toBe(local);
    expect(mergeDrawingText(local, local, local, new Set([id(1)]))).toBe(local);
  });

  it('merges a drawing in a text of thousands of lines', () => {
    const text = (drawing: number, change: string) =>
      [change, ...Array.from({ length: 1500 }, (_, n) => `Line ${n}`), note([drawing]), 'End'].join('\n');
    const merged = mergeDrawingText(text(2, 'Local'), text(3, 'Server'), text(1, 'First'), new Set([1, 2, 3].map(id)));
    expect(merged).toBe(text(2, 'Local').replace('\nEnd', `\n${note([3])}\nEnd`));
  });
});

describe('mergedAttachmentIds', () => {
  it('has the attachment of every page of a merged note', () => {
    for (const local of sides(4)) {
      for (const server of sides(5)) {
        const [localText, serverText] = [note(local), note(server)];
        const merged = mergeDrawingText(localText, serverText, note(ANCESTOR), 'all');
        const kept = mergedAttachmentIds({
          merged, local: localText, server: serverText,
          localIds: local.map(id), serverIds: server.map(id), drawingIds: 'all',
        });
        expect(new Set(kept)).toEqual(named(merged));
        expect(kept.length).toBe(named(merged).size);
      }
    }
  });
});
