import type { Attachment } from '../types';

/** A label as it has to be written between the brackets of a link or image */
export const escapeLabel = (label: string): string => label.replace(/[[\]\\]/g, '\\$&');

/**
 * Markdown that shows an attachment. It's referred to by id, as a paste is: a link
 * destination can't hold the spaces a filename can.
 */
export function attachmentMarkdown(attachment: Attachment, filename: string, attachmentLabel: string): string {
  const label = escapeLabel(filename);

  return attachment.mimeType.startsWith('image/')
    ? `![${label}](attachment:${attachment.id})`
    : `[${attachmentLabel}: ${label}](attachment:${attachment.id})`;
}

/** The target of a link, image or `[label]:` definition that points at an attachment. */
const ATTACHMENT_TARGET = /(\]\(\s*<?|^[ \t>]*\[(?:\\.|[^\\\]\n])+\]:[ \t]*<?)attachment:([^\s<>()"']+)/gm;

/** Length of a UUID written without hyphens. */
const UNHYPHENATED_LENGTH = 32;

/**
 * Point attachment references at new ids, keeping the form each was written in. For a
 * note whose attachments have been copied under ids of their own.
 *
 * The text may come from a file, so each reference is looked up, however many ids there
 * are. The TUI's `rewrite_attachment_references` and iOS's `NoteCombining` have the same rule.
 */
export function rewriteAttachmentReferences(content: string, idMap: ReadonlyMap<string, string>): string {
  const bare = (id: string) => id.replace(/-/g, '');
  const unhyphenated = new Map<string, string>();
  for (const [oldId, newId] of idMap) {
    if (!unhyphenated.has(bare(oldId))) unhyphenated.set(bare(oldId), bare(newId));
  }

  return content.replace(ATTACHMENT_TARGET, (match: string, lead: string, ref: string) => {
    const exact = idMap.get(ref);
    if (exact !== undefined) return `${lead}attachment:${exact}`;

    // As the preview resolves it: the id without hyphens, then anything, such as ".png"
    const newId = unhyphenated.get(ref.slice(0, UNHYPHENATED_LENGTH));
    return newId === undefined ? match : `${lead}attachment:${newId}${ref.slice(UNHYPHENATED_LENGTH)}`;
  });
}
