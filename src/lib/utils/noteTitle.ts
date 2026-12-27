/**
 * Note Title Utilities
 *
 * Provides functions for extracting and managing note titles.
 * Supports custom titles via t: or title: tag prefixes, falling back to first line extraction.
 */

import { TITLE_TAG_PREFIX, isTitleTag, getTitleFromTag } from './virtualTags';

/**
 * Interface for note data needed for title extraction.
 */
export interface NoteTitleData {
  content: string;
  tags: string[];
}

/**
 * The label that starts at `start` in a line, with its escapes undone, and the index of
 * the bracket that closes it. Null if it has none, or has a bracket that isn't escaped.
 */
export function readLabel(line: string, start: number): { label: string; end: number } | null {
  let end = start;
  while (line[end] !== ']') {
    if (end >= line.length || line[end] === '[') return null;
    end += line[end] === '\\' ? 2 : 1;
  }
  return { label: line.slice(start, end).replace(/\\([[\]\\])/g, '$1'), end };
}

/**
 * The label of a line that is exactly one `![label](target)` or
 * `[label](attachment:…)`, trimmed, or null for any other line. The grammar is in
 * docs/note-title-fixture.json.
 */
function referenceLabel(line: string): string | null {
  const isImage = line.startsWith('![');
  if (!(isImage || line.startsWith('[')) || !line.endsWith(')')) return null;

  const read = readLabel(line, isImage ? 2 : 1);
  if (!read || line[read.end + 1] !== '(') return null;

  const target = read.end + 2;
  if (!isImage && !line.startsWith('attachment:', target)) return null;

  // The last bracket closes the target, unless something closed it earlier
  const last = line.length - 1;
  let depth = 1;
  for (let i = target; i <= last; i++) {
    if (line[i] === '\\') i++;
    else if (line[i] === '(') depth++;
    else if (line[i] === ')') {
      depth--;
      if (i === last) return read.label.trim();
      if (depth === 0) return null;
    }
  }
  return null;
}

/**
 * The title of a note, by the one rule every client follows: the cases are in
 * docs/note-title-fixture.json. A t: or title: tag gives it; otherwise it is the
 * first non-empty line without its markdown, or the label of a picture or attachment
 * reference that is all there is on that line. Wiki links, the alphabetical sort and
 * the note list all use this, so a note has one name everywhere.
 *
 * @returns The title, or '' for a note that has none
 */
export function noteTitle(note: NoteTitleData): string {
  // Check for title tag first (supports t: and title: prefixes)
  const titleTag = note.tags.find((tag) => isTitleTag(tag));
  if (titleTag) {
    const title = getTitleFromTag(titleTag)?.trim();
    if (title) return title;
  }

  // Fall back to first non-empty line, without splitting a body that can be megabytes
  let text = note.content.trimStart();
  let line = '';
  while (text) {
    const lineEnd = text.indexOf('\n');
    line = (lineEnd === -1 ? text : text.slice(0, lineEnd)).trim();
    const label = referenceLabel(line);
    if (label === null) break;
    if (label) return label;
    // A reference with an empty label counts as an empty line
    line = '';
    text = lineEnd === -1 ? '' : text.slice(lineEnd).trimStart();
  }

  return line
    .replace(/^#+\s*/, '')      // Heading markers
    .replace(/\*\*|__/g, '')    // Bold
    .replace(/\*|_/g, '')       // Italic
    .replace(/`/g, '')          // Code
    .trim();
}

/**
 * The title to show for a note: noteTitle, or a placeholder for a note without one.
 *
 * @param note The note data (content and tags)
 * @returns The note title
 */
export function getNoteTitle(note: NoteTitleData): string {
  return noteTitle(note) || 'Untitled';
}

/**
 * Get the title tag value (without prefix), or undefined if not present.
 *
 * @param tags Array of tags
 * @returns The title value or undefined
 */
export function getTitleTagValue(tags: string[]): string | undefined {
  const titleTag = tags.find((tag) => isTitleTag(tag));
  return titleTag ? getTitleFromTag(titleTag) : undefined;
}

/**
 * Check if a note has a custom title tag.
 *
 * @param tags Array of tags
 * @returns true if the note has a t: or title: tag
 */
export function hasCustomTitle(tags: string[]): boolean {
  return tags.some((tag) => isTitleTag(tag));
}

/**
 * Set the title tag, removing any existing title tags.
 * Returns a new tags array (does not mutate the input).
 * Always uses the canonical 't:' prefix for new tags.
 *
 * @param tags Current tags array
 * @param title The new title (empty string removes the tag)
 * @returns New tags array with the title tag set
 */
export function setTitleTag(tags: string[], title: string): string[] {
  // Filter out any existing title tags (both t: and title: prefixes)
  const filtered = tags.filter((tag) => !isTitleTag(tag));

  // Add new title tag if title is non-empty (using canonical t: prefix)
  if (title.trim()) {
    return [...filtered, `${TITLE_TAG_PREFIX}${title.trim()}`];
  }

  return filtered;
}

/**
 * Remove the title tag from tags array.
 * Returns a new tags array (does not mutate the input).
 *
 * @param tags Current tags array
 * @returns New tags array without any title tags
 */
export function removeTitleTag(tags: string[]): string[] {
  return tags.filter((tag) => !isTitleTag(tag));
}
