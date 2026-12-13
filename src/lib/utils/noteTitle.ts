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
 * The title of a note, by the one rule every client follows: the cases are in
 * docs/note-title-fixture.json. A t: or title: tag gives it; otherwise it is the
 * first non-empty line without its markdown. Wiki links, the alphabetical sort and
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
  const text = note.content.trimStart();
  const lineEnd = text.indexOf('\n');
  return (lineEnd === -1 ? text : text.slice(0, lineEnd))
    .trim()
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
