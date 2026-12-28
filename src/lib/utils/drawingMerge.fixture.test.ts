/**
 * Merging the drawings of a conflicted note, by the rule shared with iOS through
 * docs/drawing-merge-fixture.json: both clients have to resolve a conflict to the same note.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { drawingIdsFrom, drawingsDiffer, mergeDrawingText, mergedAttachmentIds } from './drawingMerge';

type DrawingIds = string[] | 'all';
interface Attached { drawings: string[]; others: string[] }

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/drawing-merge-fixture.json'), 'utf-8')
) as {
  drawingIds: Array<{ name: string; ancestor: string | null; attached: Attached; expected: string[] }>;
  merge: Array<{
    name: string; ancestor: string | null; local: string; server: string;
    attached?: Attached; drawingIds: DrawingIds; expected: string;
  }>;
  attachments: Array<{
    name: string; merged: string; local: string; server: string;
    localIds: string[]; serverIds: string[]; drawingIds: DrawingIds; expected: string[];
  }>;
  differ: Array<{ name: string; local: string; server: string; drawingIds: DrawingIds; expected: boolean }>;
};

const asSet = (ids: DrawingIds) => (ids === 'all' ? ids : new Set(ids));
const inAnyCase = (ids: Iterable<string>) => new Set([...ids].map(id => id.toLowerCase()));
const withAttached = fixture.merge.filter(({ attached }) => attached);

describe('drawing merge fixture', () => {
  it('is loaded', () => {
    expect(fixture.drawingIds.length).toBeGreaterThanOrEqual(8);
    expect(withAttached.length).toBeGreaterThanOrEqual(3);
    expect(fixture.merge.length).toBeGreaterThanOrEqual(50);
    expect(fixture.attachments.length).toBeGreaterThanOrEqual(10);
    expect(fixture.differ.length).toBeGreaterThanOrEqual(10);
  });

  it.each(fixture.drawingIds)('drawingIds: $name', ({ ancestor, attached, expected }) => {
    expect(inAnyCase(drawingIdsFrom(ancestor, attached))).toEqual(inAnyCase(expected));
  });

  it.each(withAttached)('the drawingIds of a merge follow from its attachments: $name', ({ ancestor, attached, drawingIds }) => {
    expect(inAnyCase(drawingIdsFrom(ancestor, attached!))).toEqual(inAnyCase(drawingIds as string[]));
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
