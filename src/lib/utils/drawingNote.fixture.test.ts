/**
 * The pages of a Drawing note, by the rule shared with iOS through
 * docs/drawing-note-fixture.json: what either client writes, the other has to read.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import {
  isOnlyPages,
  pageLine,
  readDrawingNote,
  withPageAppended,
  withPageMoved,
  withPageRemoved,
  withPageRenamed,
} from './drawingNote';
import { noteTitle } from './noteTitle';

type Edit = { name: string; content: string; expected: string } & (
  | { op: 'append' | 'rename'; args: { attachmentId: string; label: string } }
  | { op: 'remove'; args: { attachmentId: string } }
  | { op: 'move'; args: { attachmentId: string; toIndex: number } }
);

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/drawing-note-fixture.json'), 'utf-8')
) as {
  read: Array<{ name: string; content: string; pages: Array<{ label: string; attachmentId: string }>; isOnlyPages: boolean }>;
  edit: Edit[];
  line: Array<{ name: string; label: string; attachmentId: string; expected: string }>;
};

function apply({ content, ...edit }: Edit): string {
  switch (edit.op) {
    case 'append': return withPageAppended(content, edit.args.label, edit.args.attachmentId);
    case 'remove': return withPageRemoved(content, edit.args.attachmentId);
    case 'move': return withPageMoved(content, edit.args.attachmentId, edit.args.toIndex);
    case 'rename': return withPageRenamed(content, edit.args.attachmentId, edit.args.label);
  }
}

describe('drawing note fixture', () => {
  it('is loaded', () => {
    expect(fixture.read.length).toBeGreaterThanOrEqual(50);
    expect(fixture.edit.length).toBeGreaterThanOrEqual(35);
    expect(fixture.line.length).toBeGreaterThanOrEqual(10);
  });

  it.each(fixture.read)('reads $name', ({ content, pages, isOnlyPages: expected }) => {
    expect(readDrawingNote(content).pages.map(({ label, attachmentId }) => ({ label, attachmentId }))).toEqual(pages);
    expect(isOnlyPages(content)).toBe(expected);
  });

  it.each(fixture.read.flatMap(({ name, pages }) => pages.map(page => ({ name, ...page }))))(
    'the title of a note with the page of $name is its label', ({ label, attachmentId }) => {
      expect(noteTitle({ content: pageLine(label, attachmentId), tags: [] })).toBe(label.trim());
    });

  it.each(fixture.edit)('$name', edit => {
    expect(apply(edit)).toBe(edit.expected);
  });

  it.each(fixture.line)('writes $name', ({ label, attachmentId, expected }) => {
    expect(pageLine(label, attachmentId)).toBe(expected);
  });
});
