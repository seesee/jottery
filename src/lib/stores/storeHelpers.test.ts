import { describe, it, expect } from 'vitest';
import { clearDecryptedState } from './storeHelpers';
import { toast } from '../utils/toast.svelte';

describe('clearDecryptedState', () => {
  // A toast can name an attachment, and would still be there after a quick unlock
  it('takes down every toast', () => {
    toast.error('Not synced: plan.png');
    toast.info('Something to do', { label: 'Do it', onClick: () => undefined });

    clearDecryptedState();

    expect(toast.items).toEqual([]);
  });
});
