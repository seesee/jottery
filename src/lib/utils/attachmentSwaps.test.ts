import { describe, it, expect } from 'vitest';
import type { Attachment } from '../types';
import { findSwaps } from './attachmentSwaps';

const [a, b, c, x, y] = ['a', 'b', 'c', 'x', 'y'].map(id => ({ id, mimeType: 'image/png' }) as Attachment);
const pdf = { id: 'pdf', mimeType: 'application/pdf' } as Attachment;

const swaps = (before: Attachment[], attachments: Attachment[], shown = attachments) =>
  [...findSwaps(before, { attachments, content: shown.map(({ id }) => `![](attachment:${id})`).join() })]
    .map(([old, { id }]) => old + id);

describe('findSwaps', () => {
  it.each([
    ['one of several', [a, b, c], [a, x, c], ['bx']],
    ['two side by side', [a, b, c], [x, y, c], ['ax', 'by']],
    ['one, with another added after it', [a], [x, b], ['ax']],
    ['nothing changed', [a, b], [a, b], []],
    ['one removed', [a, b], [a], []],
    ['one added', [a], [a, x], []],
    ['one removed and one added elsewhere', [a, b], [b, x], []],
    ['a file of another type', [a], [pdf], []],
  ])('%s', (_name, before, after, expected) => {
    expect(swaps(before, after)).toEqual(expected);
  });

  it('is none if the text does not show the new one, or still shows the old', () => {
    expect(swaps([a], [x], [])).toEqual([]);
    expect(swaps([a], [x], [a, x])).toEqual([]);
  });
});
