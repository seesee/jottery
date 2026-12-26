import type { Attachment } from '../types';

/**
 * Markdown that shows an attachment. It's referred to by id, as a paste is: a link
 * destination can't hold the spaces a filename can.
 */
export function attachmentMarkdown(attachment: Attachment, filename: string, attachmentLabel: string): string {
  const label = filename.replace(/[[\]\\]/g, '\\$&');

  return attachment.mimeType.startsWith('image/')
    ? `![${label}](attachment:${attachment.id})`
    : `[${attachmentLabel}: ${label}](attachment:${attachment.id})`;
}

/** The target of a link, image or `[label]:` definition that points at an attachment. */
const ATTACHMENT_TARGET = /(\]\(\s*<?|^[ \t>]*\[(?:\\.|[^\\\]\n])+\]:[ \t]*<?)attachment:([^\s<>()"']+)/gm;

/**
 * Point attachment references at new ids, keeping the form each was written in. For a
 * note whose attachments have been copied under ids of their own.
 */
export function rewriteAttachmentReferences(content: string, idMap: ReadonlyMap<string, string>): string {
  const bare = (id: string) => id.replace(/-/g, '');

  return content.replace(ATTACHMENT_TARGET, (match: string, lead: string, ref: string) => {
    const exact = idMap.get(ref);
    if (exact !== undefined) return `${lead}attachment:${exact}`;

    // As the preview resolves it: the id without hyphens, then anything, such as ".png"
    for (const [oldId, newId] of idMap) {
      const prefix = bare(oldId);
      if (prefix && ref.startsWith(prefix)) {
        return `${lead}attachment:${bare(newId)}${ref.slice(prefix.length)}`;
      }
    }

    return match;
  });
}
