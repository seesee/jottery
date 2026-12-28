import { escapeLabel } from './attachmentMarkdown';
import { readLabel } from './noteTitle';

/**
 * The content of a Drawing note: one line for each page, which is an image reference to
 * the page's attachment. Lines that are anything else are kept as they are, and where
 * they are.
 */

/** The `syntaxLanguage` of a Drawing note */
export const DRAWING_LANGUAGE = 'drawing';

export interface DrawingPage {
  /** Counted from 0 */
  line: number;
  label: string;
  /** As the note has it, so compare it whatever its case */
  attachmentId: string;
}

export interface DrawingContent {
  pages: DrawingPage[];
  /** Every line that is neither a page nor blank */
  other: { line: number; text: string }[];
}

/** A line of a note, as every function here reads one */
export interface DrawingLine {
  text: string;
  /** The line break after it, if any */
  end: string;
  /** The page that it stands for, if any */
  page: Omit<DrawingPage, 'line'> | null;
}

const REFERENCE_START = '![';
const REFERENCE_END = /^\]\(attachment:([0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})\)$/;
const REFERENCE_END_LENGTH = '](attachment:)'.length + 36;
const FENCE_START = /^\s*`{3,}[^`]*$/;
const FENCE_END = /^\s*`{3,}\s*$/;

export function splitLines(content: string): DrawingLine[] {
  const lines = content.split('\n').map((line, index, { length }): DrawingLine => {
    const [text, end] = index === length - 1 ? [line, ''] : line.endsWith('\r') ? [line.slice(0, -1), '\r\n'] : [line, '\n'];
    return { text, end, page: readPage(text) };
  });

  // A code block is text. One that never ends isn't one, or no page could be added below it.
  let start = -1;
  lines.forEach(({ text }, index) => {
    if (start === -1) {
      if (FENCE_START.test(text)) start = index;
    } else if (FENCE_END.test(text)) {
      for (const line of lines.slice(start, index)) line.page = null;
      start = -1;
    }
  });
  return lines;
}

export const joinLines = (lines: readonly Pick<DrawingLine, 'text' | 'end'>[]) => lines.map(({ text, end }) => text + end).join('');

/**
 * The page that a line stands for. Its label is read as the title rule reads it, so that
 * the first page's label is the note's title. A line can be megabytes long, so only its
 * end is matched against a pattern.
 */
function readPage(text: string): DrawingLine['page'] {
  const line = text.trim();
  const labelEnd = line.length - REFERENCE_END_LENGTH;
  if (!line.startsWith(REFERENCE_START) || labelEnd < REFERENCE_START.length) return null;

  const end = REFERENCE_END.exec(line.slice(labelEnd));
  const read = end && readLabel(line, REFERENCE_START.length);
  return read?.end === labelEnd ? { label: read.label, attachmentId: end![1] } : null;
}

const isPage = ({ page }: DrawingLine, attachmentId: string) =>
  page?.attachmentId.toLowerCase() === attachmentId.toLowerCase();

export function readDrawingNote(content: string): DrawingContent {
  const pages: DrawingPage[] = [];
  const other: DrawingContent['other'] = [];
  splitLines(content).forEach(({ text, page }, line) => {
    if (page) pages.push({ line, ...page });
    else if (text.trim()) other.push({ line, text });
  });
  return { pages, other };
}

/** Text of a drawing that is read for its summary: some thousand pages of it */
const SUMMARY_READS = 200_000;

/**
 * The number of pages and the start of any other text, for the note list. That asks for
 * every drawing, so of a huge one only the start is read.
 */
export function drawingSummary(content: string, length: number): { pages: number; text: string } {
  let start = content.slice(0, SUMMARY_READS);
  // Not a line that was cut, unless there is no other
  if (start.length < content.length) start = start.slice(0, start.lastIndexOf('\n') + 1) || start;

  const { pages, other } = readDrawingNote(start);
  let text = '';
  for (const line of other) {
    if (text.length >= length) break;
    text += (text && ' ') + line.text.trim();
  }
  return { pages: pages.length, text: text.slice(0, length) };
}

export function pageLine(label: string, attachmentId: string): string {
  return `![${escapeLabel(label.replace(/[\r\n]+/g, ' '))}](attachment:${attachmentId})`;
}

/** Add a page as the last line, in place of any blank lines at the end */
export function withPageAppended(content: string, label: string, attachmentId: string): string {
  const lines = splitLines(content);
  while (lines.length > 0 && !lines[lines.length - 1].text.trim()) lines.pop();

  const last = lines.pop();
  if (last) lines.push({ ...last, end: content.includes('\r\n') ? '\r\n' : '\n' });
  return joinLines(lines) + pageLine(label, attachmentId);
}

/** Take a page out: every line of it, as its attachment goes too */
export function withPageRemoved(content: string, attachmentId: string): string {
  const lines = splitLines(content);
  const kept = lines.filter(line => !isPage(line, attachmentId));
  if (kept.length === lines.length) return content;

  // The last line has no line break, whichever that now is
  const last = kept.pop();
  return last ? joinLines(kept) + last.text : '';
}

/**
 * Put a page at an index among the pages. They change places with each other only, so
 * all other text stays on its line. Of a page that is there twice, the first moves.
 */
export function withPageMoved(content: string, attachmentId: string, toIndex: number): string {
  const lines = splitLines(content);
  const pageLines = lines.filter(({ page }) => page);
  const from = pageLines.findIndex(line => isPage(line, attachmentId));
  if (from === -1) return content;

  const texts = pageLines.map(({ text }) => text);
  const [moved] = texts.splice(from, 1);
  texts.splice(Math.max(0, toIndex), 0, moved);
  pageLines.forEach((line, index) => { line.text = texts[index]; });
  return joinLines(lines);
}

/** Change a page's label, on every line of it, and nothing round it */
export function withPageRenamed(content: string, attachmentId: string, label: string): string {
  return joinLines(splitLines(content).map(line => {
    if (!line.page || !isPage(line, attachmentId)) return line;
    const { text, page } = line;
    const [before, after] = [text.length - text.trimStart().length, text.trimEnd().length];
    return { ...line, text: text.slice(0, before) + pageLine(label, page.attachmentId) + text.slice(after) };
  }));
}

/** Whether a note can become a Drawing note without text that its pages wouldn't show */
export function isOnlyPages(content: string): boolean {
  return readDrawingNote(content).other.length === 0;
}
