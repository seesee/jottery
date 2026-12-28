/**
 * Merging the drawings of a conflicted note, by the rule shared with iOS through
 * docs/drawing-merge-fixture.json: both clients have to resolve a conflict to the same note.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { drawingsDiffer, mergeDrawingText, mergedAttachmentIds } from './drawingMerge';

type DrawingIds = string[] | 'all';

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/drawing-merge-fixture.json'), 'utf-8')
) as {
  merge: Array<{ name: string; ancestor: string | null; local: string; server: string; drawingIds: DrawingIds; expected: string }>;
  attachments: Array<{
    name: string; merged: string; local: string; server: string;
    localIds: string[]; serverIds: string[]; drawingIds: DrawingIds; expected: string[];
  }>;
  differ: Array<{ name: string; local: string; server: string; drawingIds: DrawingIds; expected: boolean }>;
};

const asSet = (ids: DrawingIds) => (ids === 'all' ? ids : new Set(ids));

describe('drawing merge fixture', () => {
  it('is loaded', () => {
    expect(fixture.merge.length).toBeGreaterThanOrEqual(50);
    expect(fixture.attachments.length).toBeGreaterThanOrEqual(10);
    expect(fixture.differ.length).toBeGreaterThanOrEqual(10);
  });

  it.each(fixture.merge)('merges: $name', ({ ancestor, local, server, drawingIds, expected }) => {
    expect(mergeDrawingText(local, server, ancestor, asSet(drawingIds))).toBe(expected);
  });

  it.each(fixture.attachments)('attachments: $name', ({ expected, drawingIds, ...input }) => {
    expect(mergedAttachmentIds({ ...input, drawingIds: asSet(drawingIds) })).toEqual(expected);
  });

  it.each(fixture.differ)('differ: $name', ({ local, server, drawingIds, expected }) => {
    expect(drawingsDiffer(local, server, asSet(drawingIds))).toBe(expected);
  });
});
