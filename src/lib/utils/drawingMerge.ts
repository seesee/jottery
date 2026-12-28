import { type DrawingLine, joinLines, pageLine, splitLines } from './drawingNote';

/**
 * Merging the drawings of a note that was changed on two devices, so that none is lost.
 * The result is the local text with what the server did to its pages applied to it. The
 * rule is docs/drawing-merge-fixture.json, which iOS follows too: change them together.
 */

/** The ids that are drawings, or 'all' in a Drawing note, where every page is one */
export type DrawingIds = ReadonlySet<string> | 'all';

/** A line that is a page, with its id as it is compared */
interface Page {
  id: string;
  label: string;
  line: DrawingLine;
}

interface MergeLine {
  line: DrawingLine;
  page: Page | null;
}

const idKey = (id: string) => id.toLowerCase();

/** Whether an id is a drawing, whatever its case */
function drawingTest(drawingIds: DrawingIds): (id: string) => boolean {
  if (drawingIds === 'all') return () => true;
  const ids = new Set([...drawingIds].map(idKey));
  return id => ids.has(idKey(id));
}

/** The lines of a text, with the pages that are drawings. An empty text has none. */
function readLines(text: string, isDrawing: (id: string) => boolean): MergeLine[] {
  if (!text) return [];
  return splitLines(text).map(line => ({
    line,
    page: line.page && isDrawing(line.page.attachmentId)
      ? { id: idKey(line.page.attachmentId), label: line.page.label, line }
      : null,
  }));
}

const pagesIn = (lines: readonly MergeLine[]) => lines.flatMap(({ page }) => page ?? []);

/** The first page with each id */
function byId(pages: readonly Page[]): Map<string, Page> {
  const found = new Map<string, Page>();
  for (const page of pages) if (!found.has(page.id)) found.set(page.id, page);
  return found;
}

/**
 * The pairs of indexes at which two lists of pages match in their longest common
 * subsequence. Which one is chosen, where several are as long, is part of the rule.
 */
function align(a: readonly Page[], b: readonly Page[]): [number, number][] {
  const lengths = Array.from({ length: a.length + 1 }, () => new Uint32Array(b.length + 1));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      lengths[i][j] = a[i].id === b[j].id ? lengths[i + 1][j + 1] + 1 : Math.max(lengths[i + 1][j], lengths[i][j + 1]);
    }
  }

  const matches: [number, number][] = [];
  for (let i = 0, j = 0; i < a.length && j < b.length;) {
    if (a[i].id === b[j].id) matches.push([i++, j++]);
    else if (lengths[i + 1][j] >= lengths[i][j + 1]) i++;
    else j++;
  }
  return matches;
}

/** What a side did to the pages of the ancestor */
interface Changes {
  /** The first page with each id that the side has */
  pages: Map<string, Page>;
  /** The page that the side put in place of each id that it replaced */
  replacements: Map<string, Page>;
  /** The other way round: the id that a page of the side replaced */
  replaced: Map<Page, string>;
}

function changesOf(ancestor: readonly Page[], ancestorIds: ReadonlyMap<string, Page>, side: readonly Page[]): Changes {
  const changes: Changes = { pages: byId(side), replacements: new Map(), replaced: new Map() };
  let [i, j] = [0, 0];
  for (const [iEnd, jEnd] of [...align(ancestor, side), [ancestor.length, side.length]]) {
    const gone = ancestor.slice(i, iEnd).filter(({ id }) => !changes.pages.has(id));
    const added = side.slice(j, jEnd).filter(({ id }) => !ancestorIds.has(id));
    gone.slice(0, added.length).forEach(({ id }, index) => {
      changes.replaced.set(added[index], id);
      if (!changes.replacements.has(id)) changes.replacements.set(id, added[index]);
    });
    [i, j] = [iEnd + 1, jEnd + 1];
  }
  return changes;
}

/** A local page with another id or label. One that has them already stays to the letter. */
function rewritten(local: Page, label: string, idFrom: Page): MergeLine {
  if (local.label === label && local.id === idFrom.id) return { line: local.line, page: local };
  const { attachmentId } = idFrom.line.page!;
  const line = { text: pageLine(label, attachmentId), end: local.line.end, page: { label, attachmentId } };
  return { line, page: { id: idFrom.id, label, line } };
}

function mergeLines(localLines: MergeLine[], serverPages: Page[], ancestorPages: Page[]): MergeLine[] {
  const ancestor = byId(ancestorPages);
  const local = changesOf(ancestorPages, ancestor, pagesIn(localLines));
  const server = changesOf(ancestorPages, ancestor, serverPages);

  const merged: MergeLine[] = [];
  const mergedIds = new Set<string>();
  const add = (line: MergeLine, index = merged.length) => {
    merged.splice(index, 0, line);
    if (line.page) mergedIds.add(line.page.id);
  };
  const isNew = ({ id }: Page) => !local.pages.has(id) && !mergedIds.has(id);
  const putIn = (page: Page, index: number) =>
    add({ line: { ...page.line, end: merged[index - 1]?.line.end ?? '' }, page }, index);

  for (const line of localLines) {
    const { page } = line;
    const old = page && ancestor.get(local.replaced.get(page) ?? page.id);
    // Text, or a page that only this side has
    if (!old) {
      add(line);
      continue;
    }

    const theirs = server.pages.get(old.id) ?? server.replacements.get(old.id);
    const label = theirs && page.label === old.label ? theirs.label : page.label;
    if (page.id === old.id) {
      if (theirs && (theirs.id === old.id || isNew(theirs))) add(rewritten(page, label, theirs.id === old.id ? page : theirs));
    } else if (theirs && theirs.id !== old.id && theirs.id !== page.id) {
      add(line);
      if (isNew(theirs)) putIn(theirs, merged.length);
    } else {
      add(rewritten(page, label, page));
    }
  }

  /** Where the page is that the server has before another */
  const lastIndexOf = (id: string | undefined) => merged.findLastIndex(({ page }) => page !== null && page.id === id);
  serverPages.forEach((page, position) => {
    if (ancestor.has(page.id) || !isNew(page)) return;
    const old = server.replaced.get(page);
    if (old !== undefined && (local.pages.has(old) || local.replacements.has(old))) return;

    let after = -1;
    for (let before = position - 1; before >= 0 && after === -1; before--) {
      const { id } = serverPages[before];
      after = lastIndexOf(mergedIds.has(id) ? id : local.replacements.get(id)?.id);
    }
    const first = merged.findIndex(line => line.page);
    putIn(page, after !== -1 ? after + 1 : first !== -1 ? first : merged.length);
  });

  // Only an ancestor that has a page twice leaves any
  for (const page of serverPages) if (!ancestor.has(page.id) && isNew(page)) putIn(page, merged.length);
  return merged;
}

/** Without an ancestor: the local lines, then the pages that only the server has */
function withPagesOf(localLines: MergeLine[], serverPages: Page[]): MergeLine[] {
  const local = byId(pagesIn(localLines));
  const others = [...byId(serverPages).values()].filter(({ id }) => !local.has(id));
  return [...localLines, ...others.map(page => ({ line: { ...page.line, end: '' }, page }))];
}

/**
 * The local text with the server's changes to pages. Where both sides redrew a page, both
 * versions are kept, the local one first. The ancestor is null if it isn't known: then
 * every page of either side is kept.
 */
export function mergeDrawingText(local: string, server: string, ancestor: string | null, drawingIds: DrawingIds): string {
  const isDrawing = drawingTest(drawingIds);
  const [localLines, serverPages] = [readLines(local, isDrawing), pagesIn(readLines(server, isDrawing))];
  const merged = ancestor === null
    ? withPagesOf(localLines, serverPages)
    : mergeLines(localLines, serverPages, pagesIn(readLines(ancestor, isDrawing)));

  // The last line has no line break, and every other has one, whichever they now are
  return joinLines(merged.map(({ line: { text, end } }, index) =>
    ({ text, end: index === merged.length - 1 ? '' : end || '\n' })));
}

export interface MergedAttachments {
  merged: string;
  local: string;
  server: string;
  localIds: string[];
  serverIds: string[];
  drawingIds: DrawingIds;
}

const REFERENCE = /attachment:([0-9a-fA-F-]{36})/g;

/** The ids that a text refers to, whether in a page, among words or in a code block */
const idsNamedIn = (text: string) => new Set([...text.matchAll(REFERENCE)].map(([, id]) => idKey(id)));

/**
 * The attachments of the merged note: all but the drawings that a side had in its text and
 * the merged text has not. A drawing that was attached without a mention stays.
 */
export function mergedAttachmentIds({ merged, local, server, localIds, serverIds, drawingIds }: MergedAttachments): string[] {
  const isDrawing = drawingTest(drawingIds);
  const [inMerged, inLocal, inServer] = [merged, local, server].map(idsNamedIn);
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
  const [inLocal, inServer] = [local, server].map(text => byId(pagesIn(readLines(text, isDrawing))));
  return inLocal.size !== inServer.size || [...inLocal.keys()].some(id => !inServer.has(id));
}
