import { type DrawingLine, joinLines, pageLine, splitLines } from './drawingNote';

/**
 * Merging the drawings of a note that was changed on two devices, so that no drawing is
 * lost. The rule is docs/drawing-merge-fixture.json, which iOS follows too: change them
 * together. Text other than drawings stays as the local side has it, but for lines beside
 * a drawing that only the server changed.
 */

/** The ids that are drawings, or 'all' in a Drawing note, where every page is one */
export type DrawingIds = ReadonlySet<string> | 'all';

const idKey = (id: string) => id.toLowerCase();

/** Whether an id is a drawing, whatever its case */
function drawingTest(drawingIds: DrawingIds): (id: string) => boolean {
  if (drawingIds === 'all') return () => true;
  const ids = new Set([...drawingIds].map(idKey));
  return id => ids.has(idKey(id));
}

/** The lines of a text, where only a drawing has a page. An empty text has none. */
function readLines(text: string, isDrawing: (id: string) => boolean): DrawingLine[] {
  if (!text) return [];
  return splitLines(text).map(line =>
    line.page && !isDrawing(line.page.attachmentId) ? { ...line, page: null } : line);
}

const idsIn = (lines: readonly DrawingLine[]) =>
  new Set(lines.flatMap(({ page }) => (page ? [idKey(page.attachmentId)] : [])));

const equal = (a: readonly DrawingLine[], b: readonly DrawingLine[]) =>
  a.length === b.length && a.every(({ text }, index) => text === b[index].text);

/** Lines, then the drawings of others that they lack */
function withDrawingsOf(lines: readonly DrawingLine[], others: readonly DrawingLine[]): DrawingLine[] {
  const ids = idsIn(lines);
  return [...lines, ...others.filter(({ page }) => page && !ids.has(idKey(page.attachmentId)))];
}

/**
 * For each line of `a`, the index of the line of `b` that it matches in their longest
 * common subsequence, or -1. Which one is chosen, where several are as long, is part of
 * the rule.
 */
function align(a: readonly DrawingLine[], b: readonly DrawingLine[]): number[] {
  const matches = new Array<number>(a.length).fill(-1);
  let start = 0;
  while (start < a.length && start < b.length && a[start].text === b[start].text) {
    matches[start] = start;
    start++;
  }

  // Only which way to go is kept for each pair of lines, and the lengths of two rows
  const [rows, columns] = [a.length - start, b.length - start];
  const passesA = new Uint8Array(rows * columns);
  let below = new Uint32Array(columns + 1);
  let row = new Uint32Array(columns + 1);
  for (let i = rows - 1; i >= 0; i--) {
    for (let j = columns - 1; j >= 0; j--) {
      const passA = below[j] >= row[j + 1];
      if (passA) passesA[i * columns + j] = 1;
      row[j] = a[start + i].text === b[start + j].text ? below[j + 1] + 1 : passA ? below[j] : row[j + 1];
    }
    [below, row] = [row, below];
  }

  for (let i = 0, j = 0; i < rows && j < columns;) {
    if (a[start + i].text === b[start + j].text) matches[start + i++] = start + j++;
    else if (passesA[i * columns + j]) i++;
    else j++;
  }
  return matches;
}

/** One line for a page that was renamed on one side and redrawn on at most one, if that is all */
function mergeOnePage(a: DrawingLine[], l: DrawingLine[], s: DrawingLine[]): DrawingLine | null {
  if (a.length !== 1 || l.length !== 1 || s.length !== 1) return null;
  const [ancestor, local, server] = [a[0].page, l[0].page, s[0].page];
  if (!ancestor || !local || !server) return null;

  const redrawn = [local, server].filter(page => idKey(page.attachmentId) !== idKey(ancestor.attachmentId));
  if (redrawn.length > 1) return null;
  const { label } = local.label !== ancestor.label ? local : server;
  const { attachmentId } = redrawn[0] ?? ancestor;
  return { text: pageLine(label, attachmentId), end: l[0].end, page: { label, attachmentId } };
}

/** The lines between two that neither side changed */
function mergeChunk(a: DrawingLine[], l: DrawingLine[], s: DrawingLine[]): DrawingLine[] {
  if (![...a, ...l, ...s].some(({ page }) => page)) return l;
  if (equal(l, a)) return s;
  if (equal(s, a) || equal(l, s)) return l;

  const line = mergeOnePage(a, l, s);
  return line ? [line] : withDrawingsOf(l, s);
}

function mergeLines(local: DrawingLine[], server: DrawingLine[], ancestor: DrawingLine[]): DrawingLine[] {
  const [inLocal, inServer] = [align(ancestor, local), align(ancestor, server)];
  const merged: DrawingLine[] = [];
  let [a, l, s] = [0, 0, 0];
  const addChunk = (aEnd: number, lEnd: number, sEnd: number) => {
    for (const line of mergeChunk(ancestor.slice(a, aEnd), local.slice(l, lEnd), server.slice(s, sEnd))) merged.push(line);
    [a, l, s] = [aEnd + 1, lEnd + 1, sEnd + 1];
  };

  ancestor.forEach((_, index) => {
    if (inLocal[index] === -1 || inServer[index] === -1) return;
    addChunk(index, inLocal[index], inServer[index]);
    merged.push(local[inLocal[index]]);
  });
  addChunk(ancestor.length, local.length, server.length);
  return merged;
}

/**
 * The local text with the server's drawings merged into it. Where both sides changed a
 * page, both versions are kept, the local one first. Without an ancestor (null), the
 * server's drawings that the local text lacks go at the end.
 */
export function mergeDrawingText(local: string, server: string, ancestor: string | null, drawingIds: DrawingIds): string {
  const isDrawing = drawingTest(drawingIds);
  const [localLines, serverLines] = [readLines(local, isDrawing), readLines(server, isDrawing)];
  const merged = ancestor === null
    ? withDrawingsOf(localLines, serverLines)
    : mergeLines(localLines, serverLines, readLines(ancestor, isDrawing));

  // The last line has no line break, and every other has one, whichever they now are
  const lineBreak = local.includes('\r\n') ? '\r\n' : '\n';
  return joinLines(merged.map(({ text, end }, index) =>
    ({ text, end: index === merged.length - 1 ? '' : end || lineBreak })));
}

export interface MergedAttachments {
  merged: string;
  local: string;
  server: string;
  localIds: string[];
  serverIds: string[];
  drawingIds: DrawingIds;
}

/**
 * The attachments of the merged note: all but the drawings that a side had a line for and
 * the merged text has none for. A drawing that was attached without a line stays.
 */
export function mergedAttachmentIds({ merged, local, server, localIds, serverIds, drawingIds }: MergedAttachments): string[] {
  const isDrawing = drawingTest(drawingIds);
  const [inMerged, inLocal, inServer] = [merged, local, server].map(text => idsIn(readLines(text, isDrawing)));
  const [attachedLocally, attachedOnServer] = [localIds, serverIds].map(ids => new Set(ids.map(idKey)));

  return [...localIds, ...serverIds.filter(id => !attachedLocally.has(idKey(id)))].filter(id => {
    const key = idKey(id);
    return !isDrawing(id)
      || inMerged.has(key)
      || (attachedLocally.has(key) && !inLocal.has(key))
      || (attachedOnServer.has(key) && !inServer.has(key));
  });
}

/** Whether the two sides have different drawings, so that merging them is worth offering */
export function drawingsDiffer(local: string, server: string, drawingIds: DrawingIds): boolean {
  const isDrawing = drawingTest(drawingIds);
  const [inLocal, inServer] = [local, server].map(text => idsIn(readLines(text, isDrawing)));
  return inLocal.size !== inServer.size || [...inLocal].some(id => !inServer.has(id));
}
