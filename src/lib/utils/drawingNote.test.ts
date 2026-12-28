import { describe, expect, it } from 'vitest';
import {
  drawingSummary,
  isOnlyPages,
  pageLine,
  readDrawingNote,
  withPageAppended,
  withPageMoved,
  withPageRemoved,
  withPageRenamed,
} from './drawingNote';
import { noteTitle } from './noteTitle';

const A = '6f1e0a52-3c1d-4b6e-9a70-0c5d2f7b8e11';
const B = '7a2f1b63-4d2e-4c7f-8b81-1d6e308c9f22';
const C = '8b302c74-5e3f-4d80-9c92-2e7f419da033';

const labels = (content: string) => readDrawingNote(content).pages.map(page => page.label);
const ids = (content: string) => readDrawingNote(content).pages.map(page => page.attachmentId);
const others = (content: string) => readDrawingNote(content).other.map(({ text }) => text);

describe('readDrawingNote', () => {
  it('lists the pages in order, with their lines', () => {
    expect(readDrawingNote(`![One](attachment:${A})\n![Two](attachment:${B})`)).toEqual({
      pages: [
        { line: 0, label: 'One', attachmentId: A },
        { line: 1, label: 'Two', attachmentId: B },
      ],
      other: [],
    });
  });

  it('has nothing in an empty note', () => {
    expect(readDrawingNote('')).toEqual({ pages: [], other: [] });
    expect(readDrawingNote(' \n\t\n')).toEqual({ pages: [], other: [] });
  });

  it('skips blank lines, which still count as lines', () => {
    expect(readDrawingNote(`\n![One](attachment:${A})\n\nText`)).toEqual({
      pages: [{ line: 1, label: 'One', attachmentId: A }],
      other: [{ line: 3, text: 'Text' }],
    });
  });

  it.each([
    ['free text', 'Some words'],
    ['a target that is not a UUID', '![One](attachment:picture.png)'],
    ['a UUID with something after it', `![One](attachment:${A}.png)`],
    // A save rewrites the reference, and only knows it in lower case: the page would be lost
    ['a scheme in capitals', `![One](Attachment:${A})`],
    ['an ordinary image', '![Logo](https://example.org/a.png)'],
    ['an attachment link', `[Invoice](attachment:${A})`],
    ['text before the reference', `See ![One](attachment:${A})`],
    ['text after the reference', `![One](attachment:${A}) notes`],
    ['two references', `![One](attachment:${A})![Two](attachment:${B})`],
    ['a label whose end is escaped', `![One\\](attachment:${A})`],
    ['a reference cut short', '!['],
  ])('counts %s as other text', (_name, line) => {
    expect(readDrawingNote(`![First](attachment:${B})\n${line}`)).toEqual({
      pages: [{ line: 0, label: 'First', attachmentId: B }],
      other: [{ line: 1, text: line }],
    });
  });

  it('allows spaces round a reference, an empty label and an id in capitals', () => {
    expect(readDrawingNote(`  ![](attachment:${A.toUpperCase()}) `).pages)
      .toEqual([{ line: 0, label: '', attachmentId: A.toUpperCase() }]);
  });

  it.each(['a [b] c', 'a ] b', '[x]', 'a [b', 'a](b'])('counts a label with an unescaped bracket as other text: %s', label => {
    const line = `![${label}](attachment:${A})`;
    expect(readDrawingNote(line)).toEqual({ pages: [], other: [{ line: 0, text: line }] });
  });

  it.each(['Plan', ' spaced ', 'a \\[b\\] c', '\\\\', '**bold** _x_', '# x', '(a)', '\\a', '\u0301e'])(
    'reads no label that the title rule reads otherwise: %j', label => {
      const content = `  ![${label}](attachment:${A})\nMore`;
      const { pages } = readDrawingNote(content);
      expect(pages).toHaveLength(1);
      expect(noteTitle({ content, tags: [] })).toBe(pages[0].label.trim());
    });

  it('counts what is in a code block as other text', () => {
    const [one, two] = [pageLine('One', A), pageLine('Two', B)];
    const content = ['```', one, ' ```', two].join('\n');
    expect(ids(content)).toEqual([B]);
    expect(others(content)).toEqual(['```', one, ' ```']);
    // Nor is it changed as a page would be
    expect(withPageRemoved(content, A)).toBe(content);
    expect(withPageRenamed(content, A, 'X')).toBe(content);
    expect(withPageMoved(content, B, 0)).toBe(content);
  });

  it('still reads the pages below a code block that never ends', () => {
    expect(ids(['```', pageLine('One', A)].join('\n'))).toEqual([A]);
  });

  it('reads Windows line endings', () => {
    expect(readDrawingNote(`![One](attachment:${A})\r\nText\r\n![Two](attachment:${B})\r\n`)).toEqual({
      pages: [
        { line: 0, label: 'One', attachmentId: A },
        { line: 2, label: 'Two', attachmentId: B },
      ],
      other: [{ line: 1, text: 'Text' }],
    });
  });

  it('lists a page twice if the note does', () => {
    const line = `![One](attachment:${A})`;
    expect(readDrawingNote(`${line}\n${line}`).pages.map(page => page.line)).toEqual([0, 1]);
  });

  it('reads a note of 500 lines', () => {
    const content = Array.from({ length: 500 }, (_, n) => (n % 5 === 4 ? `text ${n}` : `![${n}](attachment:${A})`)).join('\n');
    const { pages, other } = readDrawingNote(content);
    expect(pages).toHaveLength(400);
    expect(other).toHaveLength(100);
    expect(other[99]).toEqual({ line: 499, text: 'text 499' });
  });

  it('reads a very long line', () => {
    const label = '\\[\\\\\\]'.repeat(500_000);
    expect(readDrawingNote(`![${label}](attachment:${A})`).pages).toHaveLength(1);
    expect(readDrawingNote(`![${label}`).other).toHaveLength(1);
  });
});

describe('pageLine', () => {
  it.each(['Garden plan', '', 'a [b] c', 'back\\slash', '\\', '\\[', '](attachment:x)', 'my_file *v2*'])(
    'makes a line that reads back as %j', label => {
      expect(readDrawingNote(pageLine(label, A))).toEqual({
        pages: [{ line: 0, label, attachmentId: A }],
        other: [],
      });
    });

  it('escapes brackets and backslashes', () => {
    expect(pageLine('a [b] \\', A)).toBe(`![a \\[b\\] \\\\](attachment:${A})`);
  });

  it('keeps a label on one line', () => {
    expect(pageLine('one\r\ntwo\nthree', A)).toBe(`![one two three](attachment:${A})`);
  });
});

describe('withPageAppended', () => {
  it('starts an empty note', () => {
    expect(withPageAppended('', 'One', A)).toBe(pageLine('One', A));
    expect(withPageAppended(' \n\n', 'One', A)).toBe(pageLine('One', A));
  });

  it('adds a last line, with no blank line before it', () => {
    const one = pageLine('One', A);
    const both = `${one}\n${pageLine('Two', B)}`;
    expect(withPageAppended(one, 'Two', B)).toBe(both);
    expect(withPageAppended(`${one}\n`, 'Two', B)).toBe(both);
    expect(withPageAppended(`${one}\n\n\n`, 'Two', B)).toBe(both);
  });

  it('leaves other text where it is', () => {
    const content = `Before\n\n${pageLine('One', A)}\n  After  `;
    expect(withPageAppended(content, 'Two', B)).toBe(`${content}\n${pageLine('Two', B)}`);
  });

  it('keeps Windows line endings', () => {
    expect(withPageAppended('Text\r\nmore', 'One', A)).toBe(`Text\r\nmore\r\n${pageLine('One', A)}`);
  });
});

describe('withPageRemoved', () => {
  it('leaves nothing of the only page', () => {
    expect(withPageRemoved(pageLine('One', A), A)).toBe('');
    expect(withPageRemoved(`${pageLine('One', A)}\n`, A)).toBe('');
  });

  it('removes the page wherever it is, and no other text', () => {
    const content = ['Before', pageLine('One', A), 'Between', pageLine('Two', B), 'After'].join('\n');
    expect(withPageRemoved(content, A)).toBe(['Before', 'Between', pageLine('Two', B), 'After'].join('\n'));
    expect(withPageRemoved(`Text\r\n${pageLine('One', A)}`, A)).toBe('Text');
  });

  it('removes every line of the page, however its id is written', () => {
    const content = [pageLine('One', A), pageLine('Two', B), pageLine('Again', A.toUpperCase())].join('\n');
    expect(withPageRemoved(content, A)).toBe(pageLine('Two', B));
  });

  it('changes nothing for a page that is not there', () => {
    const content = `${pageLine('One', A)}\n\nText with attachment:${B}\n`;
    expect(withPageRemoved(content, B)).toBe(content);
  });

  it('undoes an addition', () => {
    const content = `Text\n${pageLine('One', A)}`;
    expect(withPageRemoved(withPageAppended(content, 'Two', B), B)).toBe(content);
  });
});

describe('withPageMoved', () => {
  const content = [pageLine('One', A), pageLine('Two', B), pageLine('Three', C)].join('\n');

  it('puts a page at an index among the pages', () => {
    expect(ids(withPageMoved(content, A, 2))).toEqual([B, C, A]);
    expect(ids(withPageMoved(content, C, 0))).toEqual([C, A, B]);
    expect(ids(withPageMoved(content, B, 0))).toEqual([B, A, C]);
  });

  it('stops at either end', () => {
    expect(ids(withPageMoved(content, A, 99))).toEqual([B, C, A]);
    expect(ids(withPageMoved(content, C, -1))).toEqual([C, A, B]);
  });

  it('leaves other text on its own line', () => {
    const mixed = `Title\r\n${pageLine('One', A)}\r\n\r\nBetween\r\n${pageLine('Two', B)}`;
    expect(withPageMoved(mixed, B, 0))
      .toBe(`Title\r\n${pageLine('Two', B)}\r\n\r\nBetween\r\n${pageLine('One', A)}`);
  });

  it('is undone by moving the page back', () => {
    expect(withPageMoved(withPageMoved(content, A, 2), A, 0)).toBe(content);
  });

  it('changes nothing for a page that is not there, or stays', () => {
    expect(withPageMoved(pageLine('One', A), B, 0)).toBe(pageLine('One', A));
    expect(withPageMoved(content, B, 1)).toBe(content);
  });
});

describe('withPageRenamed', () => {
  it('changes the label and nothing else', () => {
    const content = `Before\n${pageLine('One', A)}\n\n${pageLine('Two', B)}\nAfter\n`;
    const renamed = withPageRenamed(content, A.toUpperCase(), 'Plan [draft]');
    expect(renamed).toBe(`Before\n${pageLine('Plan [draft]', A)}\n\n${pageLine('Two', B)}\nAfter\n`);
    expect(labels(renamed)).toEqual(['Plan [draft]', 'Two']);
    expect(others(renamed)).toEqual(['Before', 'After']);
  });

  it('keeps the spaces round it', () => {
    expect(withPageRenamed(`a\n \t${pageLine('One', A)}  \r\nb`, A, 'Two')).toBe(`a\n \t${pageLine('Two', A)}  \r\nb`);
  });

  it('changes nothing for a page that is not there', () => {
    expect(withPageRenamed(pageLine('One', A), B, 'Two')).toBe(pageLine('One', A));
  });
});

describe('isOnlyPages', () => {
  it('is so for an empty note, and for pages with or without blank lines', () => {
    expect(isOnlyPages('')).toBe(true);
    expect(isOnlyPages('  \n')).toBe(true);
    expect(isOnlyPages(`${pageLine('One', A)}\n\n${pageLine('Two', B)}\n`)).toBe(true);
  });

  it('is not so with any other text', () => {
    expect(isOnlyPages('Words')).toBe(false);
    expect(isOnlyPages(`${pageLine('One', A)}\nWords`)).toBe(false);
    expect(isOnlyPages('![Logo](https://example.org/a.png)')).toBe(false);
  });
});

describe('drawingSummary', () => {
  it('has the number of pages and the start of any other text', () => {
    const content = `${pageLine('One', A)}\n  some text \n${pageLine('Two', B)}\nmore`;
    expect(drawingSummary(content, 100)).toEqual({ pages: 2, text: 'some text more' });
    expect(drawingSummary(content, 7)).toEqual({ pages: 2, text: 'some te' });
    expect(drawingSummary('', 100)).toEqual({ pages: 0, text: '' });
  });

  it('reads no more than the start of a huge note', () => {
    const start = `${pageLine('One', A)}\n`;
    const content = start + `${'x'.repeat(99)}\n`.repeat(50_000) + pageLine('Two', B);
    expect(drawingSummary(content, 10)).toEqual({ pages: 1, text: 'xxxxxxxxxx' });
  });

  it('counts the pages of any likely drawing', () => {
    const content = Array.from({ length: 1000 }, (_, n) => pageLine(`Page ${n}`, A)).join('\n');
    expect(drawingSummary(content, 100).pages).toBe(1000);
  });
});
