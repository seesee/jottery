import { type DrawingLine, joinLines, pageLine, splitLines } from './drawingNote';

/**
 * Merging the drawings of a note that was changed on two devices, so that none is lost.
 * The result is the local text with what the server did to its pages applied to it. The
 * rule is docs/drawing-merge-fixture.json, which iOS follows too: change them together.
 */

/** The ids that are drawings, or 'all' in a Drawing note, where every page is one */
export type DrawingIds = ReadonlySet<string> | 'all';

export interface AttachedIds {
  /** The attachments of either side that are named as drawings */
  drawings: readonly string[];
  /** All the others */
  others: readonly string[];
}

/**
 * The ids that are drawings in a note that is not a Drawing note. A drawing that both
 * sides have redrawn is attached to neither, so any page of the ancestor that no side has
 * attached counts too: otherwise it wouldn't be seen as the page that both replaced.
 */
export function drawingIdsFrom(ancestor: string | null, { drawings, others }: AttachedIds): Set<string> {
  const ids = new Set(drawings);
  const attached = new Set([...drawings, ...others].map(idKey));
  for (const { page } of splitLines(ancestor ?? '')) {
    if (page && !attached.has(idKey(page.attachmentId))) ids.add(page.attachmentId);
  }
  return ids;
}

/** A line that is a page, with its id as it is compared */
interface Page {
  id: string;
  label: string;
  line: DrawingLine;
}

interface MergeLine {
  line: DrawingLine;
  page: Page | null;
  /** In a result: a page that the local side added */
  added?: boolean;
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

/** Pages that went, each with the new one in its place: one with the same label, or else the next */
function paired(gone: readonly Page[], added: readonly Page[]): [Page, Page][] {
  const left = [...added];
  const take = (index: number) => (index === -1 ? undefined : left.splice(index, 1)[0]);
  const sameLabel = gone.map(({ label }) => take(left.findIndex(page => page.label === label)));
  return gone.flatMap((page, index): [Page, Page][] => {
    const other = sameLabel[index] ?? left.shift();
    return other ? [[page, other]] : [];
  });
}

function changesOf(ancestor: readonly Page[], ancestorIds: ReadonlyMap<string, Page>, side: readonly Page[]): Changes {
  const changes: Changes = { pages: byId(side), replacements: new Map(), replaced: new Map() };
  let [i, j] = [0, 0];
  for (const [iEnd, jEnd] of [...align(ancestor, side), [ancestor.length, side.length]]) {
    const gone = ancestor.slice(i, iEnd).filter(({ id }) => !changes.pages.has(id));
    const added = side.slice(j, jEnd).filter(({ id }) => !ancestorIds.has(id));
    for (const [{ id }, page] of paired(gone, added)) {
      changes.replaced.set(page, id);
      if (!changes.replacements.has(id)) changes.replacements.set(id, page);
    }
    [i, j] = [iEnd + 1, jEnd + 1];
  }
  return changes;
}

/** Put a page of the server into a result, with the line break of the line above it */
function putIn(lines: MergeLine[], page: Page, index: number): void {
  let end = '\n';
  if (index > 0) {
    const above = lines[index - 1];
    end = above.line.end || lines[index - 2]?.line.end || '\n';
    lines[index - 1] = { ...above, line: { ...above.line, end } };
  }
  lines.splice(index, 0, { line: { ...page.line, end }, page });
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
  const add = (line: MergeLine) => {
    merged.push(line);
    if (line.page) mergedIds.add(line.page.id);
  };
  const isNew = ({ id }: Page) => !local.pages.has(id) && !mergedIds.has(id);
  const addFromServer = (page: Page, index = merged.length) => {
    putIn(merged, page, index);
    mergedIds.add(page.id);
  };

  for (const line of localLines) {
    const { page } = line;
    const old = page && ancestor.get(local.replaced.get(page) ?? page.id);
    // Text, or a page that only this side has
    if (!old) {
      add({ ...line, added: page !== null });
      continue;
    }

    const theirs = server.pages.get(old.id) ?? server.replacements.get(old.id);
    const label = theirs && page.label === old.label ? theirs.label : page.label;
    if (page.id === old.id) {
      if (theirs && (theirs.id === old.id || isNew(theirs))) add(rewritten(page, label, theirs.id === old.id ? page : theirs));
    } else if (theirs && theirs.id !== old.id && theirs.id !== page.id) {
      add(line);
      if (isNew(theirs)) addFromServer(theirs);
    } else {
      add(rewritten(page, label, page));
    }
  }

  /** Where the page is that the server has before another */
  const lastIndexOf = (id: string) => merged.findLastIndex(({ page }) => page !== null && page.id === id);
  serverPages.forEach((page, position) => {
    if (ancestor.has(page.id) || !isNew(page)) return;
    const old = server.replaced.get(page);
    if (old !== undefined && (local.pages.has(old) || local.replacements.has(old))) return;

    let above = -1;
    for (let before = position - 1; before >= 0 && above === -1; before--) {
      const { id } = serverPages[before];
      const inResult = mergedIds.has(id) ? id : local.replacements.get(id)?.id;
      if (inResult !== undefined) above = lastIndexOf(inResult);
    }
    if (above === -1) {
      const first = merged.findIndex(line => line.page);
      addFromServer(page, first === -1 ? merged.length : first);
      return;
    }
    // The local side's new pages come first
    while (merged[above + 1]?.added) above++;
    addFromServer(page, above + 1);
  });

  // Only an ancestor that has a page twice leaves any
  for (const page of serverPages) if (!ancestor.has(page.id) && isNew(page)) addFromServer(page);
  return merged;
}

/** Without an ancestor: the local lines, then the pages that only the server has */
function withPagesOf(localLines: MergeLine[], serverPages: Page[]): MergeLine[] {
  const local = byId(pagesIn(localLines));
  const merged = [...localLines];
  for (const page of byId(serverPages).values()) if (!local.has(page.id)) putIn(merged, page, merged.length);
  return merged;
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

  // The last line has no line break, whichever that now is
  const last = merged.pop();
  return last ? joinLines(merged.map(({ line }) => line)) + last.line.text : '';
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

/**
 * The attachments of the merged note: all but the drawings that were a page of the side
 * they come from, and that the merged text mentions nowhere, be it among words or in a
 * code block. A drawing that was attached without a page stays.
 */
export function mergedAttachmentIds({ merged, local, server, localIds, serverIds, drawingIds }: MergedAttachments): string[] {
  const isDrawing = drawingTest(drawingIds);
  const mentioned = new Set([...merged.matchAll(REFERENCE)].map(([, id]) => idKey(id)));
  const [localPages, serverPages] = [local, server].map(text => byId(pagesIn(readLines(text, isDrawing))));
  const [attachedLocally, attachedOnServer] = [localIds, serverIds].map(ids => new Set(ids.map(idKey)));

  return [...localIds, ...serverIds.filter(id => !attachedLocally.has(idKey(id)))].filter(id => {
    const key = idKey(id);
    return !isDrawing(id)
      || mentioned.has(key)
      || (attachedLocally.has(key) && !localPages.has(key))
      || (attachedOnServer.has(key) && !serverPages.has(key));
  });
}

/** Whether the two sides have different drawings, so that merging them is worth offering */
export function drawingsDiffer(local: string, server: string, drawingIds: DrawingIds): boolean {
  const isDrawing = drawingTest(drawingIds);
  const [inLocal, inServer] = [local, server].map(text => byId(pagesIn(readLines(text, isDrawing))));
  return inLocal.size !== inServer.size || [...inLocal.keys()].some(id => !inServer.has(id));
}
