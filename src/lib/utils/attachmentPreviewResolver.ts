/**
 * Attachment Preview Resolver
 *
 * Handles resolving attachment references in preview HTML to blob URLs.
 * Extracted from EditorPane for better testability and reusability.
 */

import type { Attachment } from '../types';
import { attachmentService, cryptoService, keyManager } from '../services';
import { isDrawingAttachment, loadDrawing } from '../services/inkService';
import { imageObjectUrl } from './safeObjectUrl';
import { translate } from './translate';

export interface AttachmentResolverOptions {
  /** Container element to search for attachment references */
  container: Element;
  /** List of attachments available for resolution */
  attachments: Attachment[];
  /** Set of blob URLs to track for cleanup */
  blobUrls: Set<string>;
  /** Callback when an attachment download link is clicked */
  onPreviewAttachment?: (attachment: Attachment) => void;
  /** Called when a drawing's edit button is pressed. Leave it out for a read-only note. */
  onEditDrawing?: (attachment: Attachment) => void;
  /** i18n function for error messages */
  getErrorMessage?: () => string;
}

/**
 * Resolve all attachment references in a preview container.
 * Processes images by ID, images by filename, and download links.
 */
export async function resolveAttachmentPreviews(options: AttachmentResolverOptions): Promise<void> {
  const { container, attachments, blobUrls, onPreviewAttachment, onEditDrawing, getErrorMessage } = options;

  const masterKey = keyManager.getMasterKey();
  if (!masterKey) return;

  await Promise.all([
    resolveImagesById(container, attachments, blobUrls, onEditDrawing),
    resolveImagesByFilename(container, attachments, blobUrls, masterKey.key, onEditDrawing),
    resolveDownloadLinksById(container, attachments, onPreviewAttachment),
    resolveDownloadLinksByFilename(container, attachments, onPreviewAttachment, masterKey.key, getErrorMessage),
  ]);
  revokeUnused(container, blobUrls);
}

/** Let go of files that were shown and no longer are, such as a drawing that was edited */
export function revokeUnused(container: Element, blobUrls: Set<string>): void {
  const used = new Set([...container.querySelectorAll('img')].map(img => img.getAttribute('src')));
  for (const url of blobUrls) {
    if (used.has(url)) continue;
    URL.revokeObjectURL(url);
    blobUrls.delete(url);
  }
}

/** What `loadDrawing` said of an image, so that its control can follow the note's state */
const DRAWING_KIND = 'data-drawing';

/**
 * Show an attachment in an `<img>`. If it's a drawing, it also gets an edit button, or a
 * line that says why it can't be edited. Can be called again and again: what is there
 * already stays.
 */
export async function showAttachmentImage(
  img: HTMLImageElement,
  attachment: Attachment,
  blobUrls: Set<string>,
  onEditDrawing?: (attachment: Attachment) => void
): Promise<void> {
  if (img.getAttribute('data-loaded') !== 'true') {
    const loaded = await isDrawingAttachment(attachment)
      ? await loadDrawing(attachment)
      : { kind: 'plain' as const, file: await attachmentService.getAttachmentData(attachment) };
    img.setAttribute(DRAWING_KIND, loaded.kind);

    // A drawing that hasn't arrived is looked for again next time
    if (loaded.kind !== 'missing') {
      const blobUrl = await imageObjectUrl(loaded.file);
      blobUrls.add(blobUrl);
      img.setAttribute('src', blobUrl);
      img.setAttribute('data-loaded', 'true');
    }
  }
  showDrawingControl(img, attachment.id, onEditDrawing && (() => onEditDrawing(attachment)));
}

/** The element around a drawing's image that its control is placed in */
function figureAround(img: HTMLElement): HTMLElement | null {
  const parent = img.parentElement;
  if (!parent || parent.classList.contains('drawing-figure')) return parent;
  // Svelte finds the preview's top level by its first and last nodes, so those must stay
  if (parent.hasAttribute('data-preview-container')) return null;

  const figure = document.createElement('span');
  figure.className = 'drawing-figure';
  img.replaceWith(figure);
  figure.append(img);
  return figure;
}

/** How many images have been given an id */
let images = 0;

function showDrawingControl(img: HTMLElement, attachmentId: string, onEdit?: () => void): void {
  const kind = img.getAttribute(DRAWING_KIND);
  const isNoteOnly = kind === 'newer' || kind === 'tooDetailed' || kind === 'missing';
  const control = isNoteOnly ? kind : kind === 'drawing' && onEdit ? 'edit' : null;
  img.hidden = kind === 'missing';

  const existing = img.parentElement?.querySelector<HTMLElement>(':scope > [data-drawing-control]');
  if (existing?.dataset.drawingControl !== control) existing?.remove();
  if (!control) return;

  const figure = figureAround(img);
  if (!figure) return;

  let element = figure.querySelector<HTMLElement>(':scope > [data-drawing-control]');
  if (!element) {
    element = document.createElement(control === 'edit' ? 'button' : 'span');
    element.dataset.drawingControl = control;
    element.className = `drawing-${control}`;
    if (element instanceof HTMLButtonElement) element.type = 'button';
    figure.append(element);
  }

  const text = translate(control === 'missing' ? 'ink.notSynced' : `ink.${control}`);
  if (element.textContent !== text) element.textContent = text;
  if (onEdit && control === 'edit') {
    element.dataset.drawingId = attachmentId;
    // Which of several it is for. The same drawing can be shown twice.
    img.id ||= `drawing-image-${++images}`;
    element.setAttribute('aria-describedby', img.id);
    element.onclick = event => {
      // The image may be in a link
      event.preventDefault();
      event.stopPropagation();
      onEdit();
    };
  }
}

/**
 * Resolve images that have data-attachment-id attributes
 */
async function resolveImagesById(
  container: Element,
  attachments: Attachment[],
  blobUrls: Set<string>,
  onEditDrawing?: (attachment: Attachment) => void
): Promise<void> {
  const images = container.querySelectorAll<HTMLImageElement>('img[data-attachment-id]');

  for (const img of images) {
    const attachmentId = img.getAttribute('data-attachment-id');
    if (!attachmentId) continue;

    // Skip if already loaded, unless its control may have to change
    if (img.getAttribute('data-loaded') === 'true' && !img.hasAttribute(DRAWING_KIND)) continue;

    try {
      // Find the attachment object to get decrypted data
      const attachment = attachments.find(a => a.data === attachmentId);
      if (attachment) {
        await showAttachmentImage(img, attachment, blobUrls, onEditDrawing);
      } else {
        console.error(`Failed to find attachment with data: ${attachmentId}`);
        img.setAttribute('alt', '[Attachment not found]');
        img.setAttribute('data-loaded', 'true');
      }
    } catch (error) {
      console.error(`Failed to load attachment ${attachmentId}:`, error);
      img.setAttribute('alt', '[Failed to load image]');
      img.setAttribute('data-loaded', 'true');
    }
  }
}

/**
 * Resolve images that have data-attachment-filename attributes (need decryption)
 */
async function resolveImagesByFilename(
  container: Element,
  attachments: Attachment[],
  blobUrls: Set<string>,
  cryptoKey: CryptoKey,
  onEditDrawing?: (attachment: Attachment) => void
): Promise<void> {
  const images = container.querySelectorAll<HTMLImageElement>('img[data-attachment-filename]');

  for (const img of images) {
    const filename = img.getAttribute('data-attachment-filename');
    if (!filename) continue;

    // Skip if already loaded, unless its control may have to change
    if (img.getAttribute('data-loaded') === 'true' && !img.hasAttribute(DRAWING_KIND)) continue;

    try {
      // Find attachment by decrypted filename
      const foundAttachment = await findAttachmentByFilename(attachments, filename, cryptoKey);

      if (foundAttachment) {
        await showAttachmentImage(img, foundAttachment, blobUrls, onEditDrawing);
      } else {
        console.error(`[Preview] No attachment found with filename: ${filename}`);
        img.setAttribute('alt', `[Attachment not found: ${filename}]`);
        img.setAttribute('data-loaded', 'true');
      }
    } catch (error) {
      console.error(`Failed to load attachment by filename ${filename}:`, error);
      img.setAttribute('alt', '[Failed to load image]');
      img.setAttribute('data-loaded', 'true');
    }
  }
}

/**
 * Resolve download links that have data-attachment-id attributes
 */
async function resolveDownloadLinksById(
  container: Element,
  attachments: Attachment[],
  onPreviewAttachment?: (attachment: Attachment) => void
): Promise<void> {
  const downloads = container.querySelectorAll('.attachment-download[data-attachment-id]');

  for (const div of downloads) {
    const attachmentId = div.getAttribute('data-attachment-id');
    if (!attachmentId) continue;

    // Skip if already processed
    if (div.classList.contains('clickable')) continue;

    const htmlDiv = div as HTMLElement;
    htmlDiv.classList.add('clickable');
    htmlDiv.style.cursor = 'pointer';

    div.addEventListener('click', async () => {
      try {
        const attachment = attachments.find(a => a.id === attachmentId);
        if (attachment && onPreviewAttachment) {
          onPreviewAttachment(attachment);
        }
      } catch (error) {
        console.error(`Failed to preview attachment ${attachmentId}:`, error);
      }
    });
  }
}

/**
 * Resolve download links that have data-attachment-filename attributes (need decryption)
 */
async function resolveDownloadLinksByFilename(
  container: Element,
  attachments: Attachment[],
  onPreviewAttachment: ((attachment: Attachment) => void) | undefined,
  cryptoKey: CryptoKey,
  getErrorMessage?: () => string
): Promise<void> {
  const downloads = container.querySelectorAll('.attachment-download[data-attachment-filename]');

  for (const div of downloads) {
    const filename = div.getAttribute('data-attachment-filename');
    if (!filename) continue;

    // Skip if already loaded
    if (div.getAttribute('data-loaded') === 'true') continue;

    try {
      // Find attachment by decrypted filename
      const foundAttachment = await findAttachmentByFilename(attachments, filename, cryptoKey);

      if (foundAttachment) {
        // Update the div with the attachment ID and mark as loaded
        div.setAttribute('data-attachment-id', foundAttachment.id);
        div.setAttribute('data-attachment-data', foundAttachment.data);
        div.setAttribute('data-loaded', 'true');
        div.removeAttribute('data-attachment-filename');

        // Skip if already has click handler
        if (div.classList.contains('clickable')) continue;

        div.classList.add('clickable');

        div.addEventListener('click', async () => {
          try {
            if (onPreviewAttachment) {
              onPreviewAttachment(foundAttachment);
            }
          } catch (error) {
            console.error(`Failed to preview attachment ${foundAttachment.id}:`, error);
          }
        });
      } else {
        // Attachment not found - show error message
        console.error(`No attachment found with filename: ${filename}`);
        div.setAttribute('data-loaded', 'true');
        div.removeAttribute('data-attachment-filename');

        // Update content to show error
        div.innerHTML = `
          <span class="text-2xl mr-2">⚠️</span>
          <div class="flex-1">
            <span class="font-medium text-red-700 dark:text-red-400">${escapeHtml(translate('markdownPreview.attachmentNotFound'))}</span>
            <span class="ml-2 text-sm text-gray-600 dark:text-gray-400">${escapeHtml(filename)}</span>
          </div>
        `;

        // Update styling to show error state
        div.classList.remove('bg-gray-50', 'dark:bg-gray-800', 'hover:bg-gray-100', 'dark:hover:bg-gray-700', 'cursor-pointer', 'border-gray-300', 'dark:border-gray-600');
        div.classList.add('bg-red-50', 'dark:bg-red-900/20', 'border-red-300', 'dark:border-red-700', 'cursor-not-allowed');
      }
    } catch (error) {
      console.error(`Failed to resolve attachment by filename ${filename}:`, error);
      div.setAttribute('data-loaded', 'true');
      div.removeAttribute('data-attachment-filename');

      // Show error state for resolution failure
      const errorMessage = getErrorMessage?.() ?? translate('editor.errors.loadingAttachment');
      div.innerHTML = `
        <span class="text-2xl mr-2">⚠️</span>
        <div class="flex-1">
          <span class="font-medium text-red-700 dark:text-red-400">${escapeHtml(errorMessage)}</span>
          <span class="ml-2 text-sm text-gray-600 dark:text-gray-400">${escapeHtml(filename)}</span>
        </div>
      `;

      div.classList.remove('bg-gray-50', 'dark:bg-gray-800', 'hover:bg-gray-100', 'dark:hover:bg-gray-700', 'cursor-pointer', 'border-gray-300', 'dark:border-gray-600');
      div.classList.add('bg-red-50', 'dark:bg-red-900/20', 'border-red-300', 'dark:border-red-700', 'cursor-not-allowed');
    }
  }
}

/**
 * Find an attachment by decrypted filename
 */
export async function findAttachmentByFilename(
  attachments: Attachment[],
  filename: string,
  cryptoKey: CryptoKey
): Promise<Attachment | null> {
  for (const attachment of attachments) {
    try {
      const encryptedFilename = JSON.parse(attachment.filename);
      const decryptedFilename = await cryptoService.decryptText(encryptedFilename, cryptoKey);

      if (decryptedFilename === filename) {
        return attachment;
      }
    } catch (err) {
      console.error('Failed to decrypt filename for attachment:', attachment.id, err);
    }
  }

  return null;
}

/**
 * Escape HTML to prevent XSS when inserting into innerHTML
 */
function escapeHtml(text: string): string {
  const div = document.createElement('div');
  div.textContent = text;
  return div.innerHTML;
}
