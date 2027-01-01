import type { Attachment } from '../types';

/**
 * The files that a stored list names. A damaged one can have holes, or be no list at all: a sync
 * holds its note back, and goes on with everything else.
 */
export const filesIn = (attachments: unknown): Attachment[] =>
  Array.isArray(attachments)
    ? (attachments as (Attachment | null | undefined)[]).filter((file): file is Attachment => typeof file?.id === 'string')
    : [];
