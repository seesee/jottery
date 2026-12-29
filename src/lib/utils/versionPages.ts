/**
 * What the version browser shows of an old version: the pages of a Drawing note, with
 * those that changed marked, and the pictures that a Markdown version needs.
 */

import { marked, type Tokens } from 'marked';
import { readDrawingNote } from './drawingNote';

export interface VersionPage {
  label: string;
  /** As the version has it, so compare it whatever its case */
  attachmentId: string;
  changed: boolean;
}

export interface VersionPages {
  pages: VersionPage[];
  changedCount: number;
  removedCount: number;
}

const pageIds = (content: string) =>
  new Set(readDrawingNote(content).pages.map(({ attachmentId }) => attachmentId.toLowerCase()));

/**
 * The pages of a version, by the rule shared with iOS through
 * docs/drawing-version-fixture.json.
 *
 * `before` is the content of the entry shown next below in the list, or null for the oldest.
 */
export function versionPages(text: string, before: string | null): VersionPages {
  const earlier = before === null ? null : pageIds(before);
  const pages = readDrawingNote(text).pages.map(({ label, attachmentId }): VersionPage => ({
    label,
    attachmentId,
    changed: earlier !== null && !earlier.has(attachmentId.toLowerCase()),
  }));
  const now = pageIds(text);

  return {
    pages,
    changedCount: pages.filter(page => page.changed).length,
    removedCount: [...(earlier ?? [])].filter(id => !now.has(id)).length,
  };
}

/** An id, or one without its hyphens with anything after it, such as ".png" */
const ATTACHMENT_ID = /^attachment:(?:([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$|([0-9a-f]{8})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{12}))/i;

/**
 * The attachment ids a Markdown version's text draws as pictures: `![…](attachment:<id>)`,
 * in order, once each. The text is parsed as the preview parses it, so what is in a code
 * block draws nothing. A reference by filename names no id, and is left out.
 */
export function picturedIds(markdown: string): string[] {
  const ids = new Map<string, string>();

  marked.walkTokens(marked.lexer(markdown, { gfm: true, breaks: true }), token => {
    if (token.type !== 'image') return;
    const match = ATTACHMENT_ID.exec((token as Tokens.Image).href);
    if (!match) return;

    const [, whole, ...groups] = match;
    const id = whole ?? groups.join('-');
    if (!ids.has(id.toLowerCase())) ids.set(id.toLowerCase(), id);
  });

  return [...ids.values()];
}
