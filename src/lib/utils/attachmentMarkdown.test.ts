import { describe, it, expect } from 'vitest';
import { attachmentMarkdown, rewriteAttachmentReferences } from './attachmentMarkdown';
import { renderMarkdown } from './markdownPreview';
import type { Attachment } from '../types';

const ID = '3f2b8c1e-7d4a-4e9b-8a6f-1c2d3e4f5a6b';
const attachment = (mimeType: string): Attachment => ({ id: ID, filename: 'x', mimeType, size: 1, data: ID });

describe('attachmentMarkdown', () => {
  it('refers to an image by id, as pasting does', () => {
    expect(attachmentMarkdown(attachment('image/png'), 'photo.png', 'Attachment')).toBe(`![photo.png](attachment:${ID})`);
  });

  it('refers to anything else with a link', () => {
    expect(attachmentMarkdown(attachment('application/pdf'), 'a.pdf', 'Attachment')).toBe(`[Attachment: a.pdf](attachment:${ID})`);
  });

  it('still renders when the name has a space, which a link destination cannot hold', () => {
    const image = attachment('image/png');
    const html = renderMarkdown(attachmentMarkdown(image, 'holiday photo.png', 'Attachment'), { attachments: [image], openLinksInNewTab: false });

    expect(html).toContain(`data-attachment-id="${ID}"`);
    expect(html).not.toContain('![');
  });

  it('escapes brackets, which would end the label early', () => {
    const image = attachment('image/png');
    const html = renderMarkdown(attachmentMarkdown(image, 'scan [final].png', 'Attachment'), { attachments: [image], openLinksInNewTab: false });

    expect(html).toContain(`data-attachment-id="${ID}"`);
  });
});

describe('rewriteAttachmentReferences', () => {
  const NEW = '9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d';
  const bare = (id: string) => id.replace(/-/g, '');
  const ids = new Map([[ID, NEW]]);

  it('rewrites image and link targets, every time they appear', () => {
    const text = `![a \\[1\\]](attachment:${ID})\n[Attachment: b](attachment:${ID} "title")\n![c](<attachment:${ID}>)`;
    expect(rewriteAttachmentReferences(text, ids))
      .toBe(`![a \\[1\\]](attachment:${NEW})\n[Attachment: b](attachment:${NEW} "title")\n![c](<attachment:${NEW}>)`);
  });

  it('rewrites a reference-style link definition', () => {
    expect(rewriteAttachmentReferences(`![a][pic]\n\n[pic]: attachment:${ID}`, ids))
      .toBe(`![a][pic]\n\n[pic]: attachment:${NEW}`);
  });

  it('keeps the unhyphenated form and any suffix, so the reference still resolves', () => {
    const result = rewriteAttachmentReferences(`![a](attachment:${bare(ID)}.png)`, ids);
    expect(result).toBe(`![a](attachment:${bare(NEW)}.png)`);
    const copy = { ...attachment('image/png'), id: NEW, data: NEW };
    expect(renderMarkdown(result, { attachments: [copy], openLinksInNewTab: false }))
      .toContain(`data-attachment-id="${NEW}"`);
  });

  it('leaves an unhyphenated id in another case alone, as the other clients do', () => {
    const text = `![a](attachment:${bare(ID).toUpperCase()}.png)`;
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });

  it('leaves a reference shorter than an unhyphenated id alone', () => {
    const text = `![a](attachment:${bare(ID).slice(0, 31)}.png)`;
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });

  it('takes the same number of steps for each reference however many ids there are', () => {
    // An import file can hold any number of both, and the tab waits for them
    const COUNT = 500;
    let steps = 0;
    class CountingMap extends Map<string, string> {
      override get(key: string) {
        steps++;
        return super.get(key);
      }
      override *[Symbol.iterator]() {
        for (const entry of super[Symbol.iterator]()) {
          steps++;
          yield entry;
        }
        return undefined;
      }
    }
    const uuid = (n: number) => `00000000-0000-4000-8000-${n.toString().padStart(12, '0')}`;
    const oldIds = Array.from({ length: COUNT }, (_, i) => uuid(i));
    const newIds = Array.from({ length: COUNT }, (_, i) => uuid(COUNT + i));
    const map = new CountingMap(oldIds.map((id, i): [string, string] => [id, newIds[i]]));
    // Every other one in the unhyphenated form
    const text = (all: string[]) =>
      all.map((id, i) => `![a](attachment:${i % 2 === 0 ? id : `${bare(id)}.png`})\n`).join('');

    steps = 0;
    expect(rewriteAttachmentReferences(text(oldIds), map)).toBe(text(newIds));
    // One for each id, to index them, and one for each reference
    expect(steps).toBe(2 * COUNT);
  });

  it('leaves the same id alone outside an attachment link target', () => {
    const text = `${ID}\nattachment:${ID}\n[x](https://example.com/${ID})\n[attachment:${ID}](note:abc)`;
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });

  it('leaves unknown ids and filenames alone', () => {
    const text = '![a](attachment:00000000-0000-4000-8000-000000000000) [b](attachment:report.pdf)';
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });

  it('rewrites a reference shown inside a code span or code block too', () => {
    // Deliberate: Markdown isn't parsed here, and the old id is dead either way.
    const text = `\`![a](attachment:${ID})\`\n\n\`\`\`\n![a](attachment:${ID})\n\`\`\``;
    expect(rewriteAttachmentReferences(text, ids))
      .toBe(`\`![a](attachment:${NEW})\`\n\n\`\`\`\n![a](attachment:${NEW})\n\`\`\``);
  });
});
