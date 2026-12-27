import { drawingErrorKey } from './drawingFlow';
import { flushPendingSave } from './pendingSave';
import { toast } from './toast.svelte';
import { translate } from './translate';

/**
 * Save what the editor holds before something happens to its note. Returns false if a
 * drawing couldn't be saved: then leave the note alone, or it would be lost. The user has
 * been told why nothing happened, wherever they were looking.
 */
export async function saveOpenNote(): Promise<boolean> {
  try {
    await flushPendingSave();
    return true;
  } catch (error) {
    console.error('[saveOpenNote] The open drawing could not be saved:', error);
    toast.error(translate(drawingErrorKey(error)));
    return false;
  }
}
