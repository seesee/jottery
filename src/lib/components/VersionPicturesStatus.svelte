<script lang="ts">
  /** What became of a version's pictures in one line or two, read out as it changes */
  import { _ } from 'svelte-i18n';
  import type { PictureState } from '../services/versionPictures';

  /** Of each picture. `failed` is one that is here but can't be shown. */
  export let states: (PictureState | 'failed' | undefined)[];

  const REASONS = [
    ['unreachable', 'versionHistory.unreachable'],
    ['not-on-server', 'versionHistory.neverUploaded'],
    ['failed', 'editor.errors.loadingAttachment'],
  ] as const;

  $: missing = REASONS
    .map(([state, key]) => ({ key, count: states.filter(each => each === state).length }))
    .filter(({ count }) => count > 0);
</script>

<!-- Always there, or what comes first wouldn't be read out -->
<div role="status">
  {#if states.includes('fetching')}
    <p class="mb-3 flex items-center gap-2 text-sm text-gray-700 dark:text-gray-300">
      <span class="h-4 w-4 animate-spin rounded-full border-b-2 border-blue-600 dark:border-blue-400" aria-hidden="true"></span>
      {$_('versionHistory.fetching')}
    </p>
  {/if}
  {#if missing.length > 0}
    <p class="mb-3 rounded-md bg-amber-50 px-3 py-1.5 text-sm text-amber-900 dark:bg-amber-900/30 dark:text-amber-100" data-testid="version-pictures-missing">
      {#each missing as { key, count } (key)}
        <span>{$_('versionHistory.picturesMissing', { values: { count } })} {$_(key)}</span>{' '}
      {/each}
    </p>
  {/if}
</div>
