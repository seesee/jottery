/** The pictures of an old version: which are on this device, and fetching the rest to look at */
import type { Attachment } from '../types';
import { attachmentRepository } from './attachmentRepository';
import { repairAttachment } from './vaultHealthService';

export type PictureState = 'here' | 'fetching' | 'unreachable' | 'not-on-server';
type Outcome = Exclude<PictureState, 'fetching'>;

/** By session, what became of each id that was asked for, so that a version opened again can show it */
const answers = new WeakMap<Set<string>, Map<string, Promise<Outcome>>>();

const isHere = async (attachment: Attachment) => !!(await attachmentRepository.getBlob(attachment.data));

async function ask(attachment: Attachment): Promise<Outcome> {
  try {
    const result = await repairAttachment(attachment.id);
    // As a restore does: what counts is whether it is stored now
    if (await isHere(attachment)) return 'here';
    return result === 'failed' ? 'unreachable' : 'not-on-server';
  } catch (error) {
    console.error(`[VersionPictures] Failed to fetch ${attachment.id}:`, error);
    return 'unreachable';
  }
}

function askOnce(attachment: Attachment, session: Set<string>): Promise<Outcome> {
  const known = answers.get(session) ?? new Map<string, Promise<Outcome>>();
  answers.set(session, known);
  const id = attachment.id.toLowerCase();
  if (!session.has(id)) {
    session.add(id);
    known.set(id, ask(attachment));
  }
  return known.get(id) ?? Promise.resolve('unreachable');
}

/**
 * Fetches those of `attachments` that this device lacks, one at a time, telling
 * `onChange(id, state)` as each settles. Returns a function that stops it: nothing is told
 * after that. An id is asked for once per `session`.
 */
export function fetchPictures(
  attachments: Attachment[],
  session: Set<string>,
  onChange: (id: string, state: PictureState) => void
): () => void {
  let isStopped = false;
  const tell = (attachment: Attachment, state: PictureState) => {
    if (!isStopped) onChange(attachment.id, state);
  };

  void (async () => {
    const missing: Attachment[] = [];
    for (const attachment of attachments) {
      if (isStopped) return;
      try {
        if (await isHere(attachment)) {
          tell(attachment, 'here');
        } else {
          missing.push(attachment);
          tell(attachment, 'fetching');
        }
      } catch (error) {
        console.error(`[VersionPictures] Failed to look for ${attachment.id}:`, error);
        tell(attachment, 'unreachable');
      }
    }
    for (const attachment of missing) {
      if (isStopped) return;
      tell(attachment, await askOnce(attachment, session));
    }
  })();

  return () => {
    isStopped = true;
  };
}
