/**
 * Drawings as a note's attachments: a PNG that carries its strokes. What a drawing is,
 * and how it is written, is in `ink/`.
 */
import { MOST_RENDER_COST, exportDrawing, isInkFilename, readInk, renderCost } from '../../../ink/src';
import type { Drawing, Rasterise } from '../../../ink/src';
import { attachmentService } from './attachmentService';
import { noteService } from './noteService';
import { NotFoundError } from '../errors';
import { inkCodec } from '../utils/inkCodec';
import { rasteriseInBrowser } from '../utils/inkRaster';
import type { Attachment, Note } from '../types';

const PNG_TYPE = 'image/png';

/** What a file is. All but a missing one come with it, as a picture to show. */
export type LoadedDrawing =
  | { kind: 'drawing'; drawing: Drawing; file: Blob }
  /** Made by a newer version: show it, don't edit it */
  | { kind: 'newer'; file: Blob }
  /** Sound, but its strokes would take seconds to show: likewise */
  | { kind: 'tooDetailed'; file: Blob }
  /** A picture without a drawing in it, or anything malformed */
  | { kind: 'plain'; file: Blob }
  /** Its file isn't on this device yet */
  | { kind: 'missing' };

async function drawingFile(drawing: Drawing, filename: string, rasterise: Rasterise): Promise<File> {
  const png = await exportDrawing(drawing, rasterise, inkCodec);
  return new File([png as Uint8Array<ArrayBuffer>], filename, { type: PNG_TYPE });
}

/** The user's own day, which is what they'd call today */
function localDate(now: Date): string {
  const twoDigits = (value: number) => String(value).padStart(2, '0');
  return `${now.getFullYear()}-${twoDigits(now.getMonth() + 1)}-${twoDigits(now.getDate())}`;
}

/** Whether an attachment is named as a drawing. Only `loadDrawing` can say that it is one. */
export async function isDrawingAttachment(attachment: Attachment): Promise<boolean> {
  return isInkFilename(await attachmentService.getDecryptedFilename(attachment));
}

export async function loadDrawing(attachment: Attachment): Promise<LoadedDrawing> {
  let file: Blob;
  try {
    file = await attachmentService.getAttachmentData(attachment);
  } catch (error) {
    if (error instanceof NotFoundError) return { kind: 'missing' };
    throw error;
  }

  const read = readInk(new Uint8Array(await file.arrayBuffer()), inkCodec);
  switch (read.kind) {
    case 'drawing':
      return renderCost(read.drawing) > MOST_RENDER_COST
        ? { kind: 'tooDetailed', file }
        : { kind: 'drawing', drawing: read.drawing, file };
    case 'newer':
      return { kind: 'newer', file };
    case 'none':
      return { kind: 'plain', file };
  }
}

/** The file of a drawing that is added to a note */
export async function newDrawingFile(
  drawing: Drawing,
  now: Date,
  rasterise: Rasterise = rasteriseInBrowser
): Promise<File> {
  return drawingFile(drawing, `Drawing ${localDate(now)}.ink.png`, rasterise);
}

/**
 * Save a drawing that was edited, under a new attachment id. The old one stays in the
 * note's history. If this throws, the note is as it was.
 */
export async function saveDrawing(
  noteId: string,
  attachment: Attachment,
  drawing: Drawing,
  rasterise: Rasterise = rasteriseInBrowser
): Promise<{ note: Note; attachment: Attachment }> {
  const edited: Drawing = { ...drawing, parent: attachment.id.toLowerCase() };
  const filename = await attachmentService.getDecryptedFilename(attachment);
  const file = await drawingFile(edited, filename, rasterise);
  return noteService.replaceAttachment(noteId, attachment.id, file);
}
