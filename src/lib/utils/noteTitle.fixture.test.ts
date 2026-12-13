/**
 * The one rule for a note's title, shared with the other clients through
 * docs/note-title-fixture.json. A wiki link, the alphabetical sort and the note
 * list all have to name a note the same way, here and on every other client.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { getNoteTitle, noteTitle } from './noteTitle';
import { renderMarkdown } from './markdownPreview';
import { searchNotes } from '../services/searchService';
import type { DecryptedNote } from '../types';

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/note-title-fixture.json'), 'utf-8')
) as {
  cases: Array<{ name: string; content: string; tags: string[]; expected: string }>;
};

const ID = '11111111-1111-4111-8111-111111111111';

function linksTo(markdown: string, notes: Array<{ id: string; content: string; tags: string[] }>): boolean {
  return renderMarkdown(markdown, { attachments: [], openLinksInNewTab: true, notes }).includes(`note:${ID}`);
}

function note(id: string, content: string, tags: string[] = []): DecryptedNote {
  return {
    id,
    createdAt: '2026-01-01T00:00:00.000Z',
    modifiedAt: '2026-01-01T00:00:00.000Z',
    content,
    tags,
    attachments: [],
    pinned: false,
    archived: false,
    deleted: false,
    version: 1,
  } as unknown as DecryptedNote;
}

describe('note title fixture', () => {
  it('is loaded', () => {
    expect(fixture.cases.length).toBeGreaterThanOrEqual(39);
  });

  for (const { name, content, tags, expected } of fixture.cases) {
    it(`${name}: ${JSON.stringify(expected)}`, () => {
      expect(noteTitle({ content, tags })).toBe(expected);
    });

    // Square brackets and a bar can't be written inside a wiki link
    if (expected && !/[[\]|]/.test(expected)) {
      it(`${name}: a wiki link finds the note by that title`, () => {
        expect(linksTo(`[[${expected}]]`, [{ id: ID, content, tags }])).toBe(true);
        expect(linksTo(`[[${expected.toUpperCase()}]]`, [{ id: ID, content, tags }])).toBe(true);
      });
    }
  }
});

describe('a note with no title', () => {
  it('is shown with a placeholder', () => {
    expect(noteTitle({ content: '', tags: [] })).toBe('');
    expect(getNoteTitle({ content: '', tags: [] })).toBe('Untitled');
    expect(getNoteTitle({ content: '###\nBody', tags: [] })).toBe('Untitled');
  });

  it('cannot be reached by a wiki link, even one that names the placeholder', () => {
    const empty = [{ id: ID, content: '', tags: [] }];

    expect(linksTo('[[Untitled]]', empty)).toBe(false);
    expect(linksTo('[[ ]]', empty)).toBe(false);
  });
});

describe('alphabetical order', () => {
  it('sorts on the title, not on the markdown in front of it', async () => {
    const notes = [
      note('plain', 'Banana'),
      note('heading', '# Cherry'),
      note('bold', '**Apple**'),
      note('tagged', 'Zebra', ['t:Aardvark']),
    ];

    const sorted = await searchNotes('', notes, 'alpha');

    expect(sorted.map(n => n.id)).toEqual(['tagged', 'bold', 'plain', 'heading']);
  });
});
