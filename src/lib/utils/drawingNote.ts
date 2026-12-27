import { escapeLabel } from './attachmentMarkdown';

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

interface Line {
  text: string;
  /** The line break after it, if any */
  end: string;
}

const REFERENCE_START = '![';
const REFERENCE_END = /\]\(attachment:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\)$/i;
const REFERENCE_END_LENGTH = '](attachment:)'.length + 36;

function splitLines(content: string): Line[] {
  return content.split('\n').map((line, index, { length }) => {
    if (index === length - 1) return { text: line, end: '' };
    return line.endsWith('\r') ? { text: line.slice(0, -1), end: '\r\n' } : { text: line, end: '\n' };
  });
}

const joinLines = (lines: readonly Line[]) => lines.map(({ text, end }) => text + end).join('');

/**
 * Whether a label, as written, runs to its end. It would stop sooner at an unescaped `](`,
 * as in the title rule, and an escape at the end would take in the closing bracket.
 */
function isWholeLabel(written: string): boolean {
  let at = 0;
  while (at < written.length) {
    if (written[at] === '\\') at += 2;
    else if (written[at] === ']' && written[at + 1] === '(') return false;
    else at += 1;
  }
  return at === written.length;
}

/**
 * The page that a line stands for. A line can be megabytes long, so only its end is
 * matched against a pattern.
 */
function readPage(text: string): Omit<DrawingPage, 'line'> | null {
  const line = text.trim();
  const labelEnd = line.length - REFERENCE_END_LENGTH;
  if (!line.startsWith(REFERENCE_START) || labelEnd < REFERENCE_START.length) return null;

  const end = REFERENCE_END.exec(line.slice(labelEnd));
  const written = line.slice(REFERENCE_START.length, labelEnd);
  if (!end || !isWholeLabel(written)) return null;
  return { label: written.replace(/\\([[\]\\])/g, '$1'), attachmentId: end[1] };
}

const isPage = ({ text }: Line, attachmentId: string) =>
  readPage(text)?.attachmentId.toLowerCase() === attachmentId.toLowerCase();

export function readDrawingNote(content: string): DrawingContent {
  const pages: DrawingPage[] = [];
  const other: DrawingContent['other'] = [];
  splitLines(content).forEach(({ text }, line) => {
    const page = readPage(text);
    if (page) pages.push({ line, ...page });
    else if (text.trim()) other.push({ line, text });
  });
  return { pages, other };
}

export function pageLine(label: string, attachmentId: string): string {
  return `![${escapeLabel(label.replace(/[\r\n]+/g, ' '))}](attachment:${attachmentId})`;
}

/** Add a page as the last line, in place of any blank lines at the end */
export function withPageAppended(content: string, label: string, attachmentId: string): string {
  const lines = splitLines(content);
  while (lines.length > 0 && !lines[lines.length - 1].text.trim()) lines.pop();

  const last = lines.pop();
  if (last) lines.push({ text: last.text, end: content.includes('\r\n') ? '\r\n' : '\n' });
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
  const pageLines = lines.filter(({ text }) => readPage(text));
  const from = pageLines.findIndex(line => isPage(line, attachmentId));
  if (from === -1) return content;

  const texts = pageLines.map(({ text }) => text);
  const [moved] = texts.splice(from, 1);
  texts.splice(Math.max(0, toIndex), 0, moved);
  pageLines.forEach((line, index) => { line.text = texts[index]; });
  return joinLines(lines);
}

/** Change a page's label, on every line of it */
export function withPageRenamed(content: string, attachmentId: string, label: string): string {
  return joinLines(splitLines(content).map(line => {
    const page = isPage(line, attachmentId) ? readPage(line.text) : null;
    return page ? { ...line, text: pageLine(label, page.attachmentId) } : line;
  }));
}

/** Whether a note can become a Drawing note without text that its pages wouldn't show */
export function isOnlyPages(content: string): boolean {
  return readDrawingNote(content).other.length === 0;
}
