/**
 * Drawings in the preview: which get an edit button, and what is shown instead. The
 * preview's DOM is real, and so are the files.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { newDrawing, writeInk } from '../../../ink/src';
import { nodeCodec, pngChunk, testPng } from '../../../ink/src/testPng';
import { spanning } from '../../../ink/src/testSession';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { keyManager } from '../services/keyManager';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import type { Attachment } from '../types';
import { resolveAttachmentPreviews } from './attachmentPreviewResolver';
import { inkCodec } from './inkCodec';
import { renderMarkdown } from './markdownPreview';

const PNG = testPng(nodeCodec);
const DRAWING = writeInk(PNG, newDrawing('plain', null), inkCodec);
const NEWER = testPng(nodeCodec, { before: [pngChunk('joIK', Uint8Array.of(2, 0))] });

describe('drawings in the preview', () => {
  let container: HTMLElement;
  let onEditDrawing: ReturnType<typeof vi.fn<(attachment: Attachment) => void>>;

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });
    container = document.createElement('div');
    onEditDrawing = vi.fn();
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  const add = (bytes: Uint8Array, name = 'd.ink.png') =>
    attachmentService.addAttachment(new File([bytes as Uint8Array<ArrayBuffer>], name, { type: 'image/png' }));

  function show(...attachments: Attachment[]) {
    const markdown = attachments.map(a => `![d](attachment:${a.id})`).join('\n\n');
    container.innerHTML = renderMarkdown(markdown, { attachments, openLinksInNewTab: false });
  }
  const resolve = (attachments: Attachment[], onEdit: typeof onEditDrawing | undefined = onEditDrawing) =>
    resolveAttachmentPreviews({ container, attachments, blobUrls: new Set(), onEditDrawing: onEdit });

  const buttons = () => [...container.querySelectorAll<HTMLButtonElement>('button')];
  const image = () => container.querySelector('img') as HTMLImageElement;

  it('gives a drawing an edit button, and says which was pressed', async () => {
    const [a, b] = [await add(DRAWING), await add(DRAWING)];
    show(a, b);
    await resolve([a, b]);

    expect(buttons().map(button => button.textContent)).toEqual(['Edit drawing', 'Edit drawing']);
    expect(image().src).toMatch(/^blob:/);
    buttons()[1].click();
    expect(onEditDrawing).toHaveBeenCalledExactlyOnceWith(b);
  });

  it.each([
    ['a picture that is no drawing, whatever its name', () => add(PNG)],
    ['a drawing by another name', () => add(DRAWING, 'photo.png')],
  ])('gives %s none', async (_name, make) => {
    const attachment = await make();
    show(attachment);
    await resolve([attachment]);
    expect(buttons()).toEqual([]);
    expect(image().src).toMatch(/^blob:/);
    expect(container.textContent?.trim()).toBe('');
  });

  it('shows one too detailed to edit, says so, and offers no editing', async () => {
    const attachment = await add(writeInk(PNG, { ...newDrawing('plain', null), strokes: [spanning(20_000)] }, inkCodec));
    show(attachment);
    await resolve([attachment]);
    expect(buttons()).toEqual([]);
    expect(image().src).toMatch(/^blob:/);
    expect(image().hidden).toBe(false);
    expect(container.textContent).toContain('This drawing is too detailed to edit here');
  });

  it('says of each button which drawing it is for', async () => {
    const [a, b] = [await add(DRAWING), await add(DRAWING)];
    container.innerHTML = renderMarkdown(`![Shed](attachment:${a.id})\n\n![Roof](attachment:${b.id})\n\n![Roof](attachment:${b.id})`, {
      attachments: [a, b], openLinksInNewTab: false,
    });
    await resolve([a, b]);
    const described = buttons().map(button => document.importNode(container, true).querySelector(`[id="${button.getAttribute('aria-describedby')}"]`));
    expect(described.map(image => image?.getAttribute('alt'))).toEqual(['Shed', 'Roof', 'Roof']);
    expect(new Set(described.map(image => image?.id)).size).toBe(3);
  });

  it('reads a drawing\'s file once', async () => {
    const read = vi.spyOn(attachmentService, 'getAttachmentData');
    const attachment = await add(DRAWING);
    show(attachment);
    await resolve([attachment]);
    expect(image().src).toMatch(/^blob:/);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('says that a newer version made it, and offers no editing', async () => {
    const attachment = await add(NEWER);
    show(attachment);
    await resolve([attachment]);
    expect(buttons()).toEqual([]);
    expect(image().src).toMatch(/^blob:/);
    expect(container.textContent).toContain('Made by a newer version of Jottery');
  });

  it('says that a drawing has not arrived, and shows it when it has', async () => {
    const attachment = await add(DRAWING);
    const blob = await attachmentRepository.getBlob(attachment.data) as ArrayBuffer;
    await attachmentRepository.deleteBlob(attachment.data);
    show(attachment);

    await resolve([attachment]);
    expect(container.textContent).toContain('hasn\'t synced to this device yet');
    expect(image().hidden).toBe(true);
    expect(buttons()).toEqual([]);

    await attachmentRepository.storeBlob(attachment.data, blob);
    await resolve([attachment]);
    expect(container.textContent?.trim()).toBe('Edit drawing');
    expect(image().hidden).toBe(false);
  });

  it('a note that is read-only shows the drawing without the button, also once it becomes so', async () => {
    const attachment = await add(DRAWING);
    show(attachment);
    await resolve([attachment]);
    expect(buttons()).toHaveLength(1);

    await resolveAttachmentPreviews({ container, attachments: [attachment], blobUrls: new Set() });
    expect(buttons()).toEqual([]);

    await resolve([attachment]);
    expect(buttons()).toHaveLength(1);
  });

  it('resolving again, or twice at once, changes nothing', async () => {
    const [drawing, newer] = [await add(DRAWING), await add(NEWER)];
    show(drawing, newer);
    await Promise.all([resolve([drawing, newer]), resolve([drawing, newer])]);
    const [button] = buttons();
    const html = container.innerHTML;

    await resolve([drawing, newer]);

    // The same element: a new one would lose the focus, and a click begun on the old
    expect(buttons()).toEqual([button]);
    expect(container.innerHTML).toBe(html);
  });

  it('lets go of the file of a drawing that was replaced, and keeps the others', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const blobUrls = new Set<string>();
    const [old, other, edited] = [await add(DRAWING), await add(PNG), await add(DRAWING)];
    show(old, other);
    await resolveAttachmentPreviews({ container, attachments: [old, other], blobUrls });
    const [oldUrl] = blobUrls;
    expect(blobUrls.size).toBe(2);

    show(edited, other);
    await resolveAttachmentPreviews({ container, attachments: [edited, other], blobUrls });

    expect(revoke).toHaveBeenCalledWith(oldUrl);
    const shown = [...container.querySelectorAll('img')].map(img => img.src);
    expect([...blobUrls].sort()).toEqual(shown.sort());
  });
});
