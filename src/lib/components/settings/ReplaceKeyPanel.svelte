<script lang="ts">
  /** Beside changing the password, as the two are easily taken for the same */
  import { _ } from 'svelte-i18n';
  import { act } from '../../services/accountScreens';
  import { canReplaceKey } from '../../services/syncAccount';
</script>

{#if $canReplaceKey}
  <div class="border border-gray-200 dark:border-gray-700 rounded-lg p-3 flex flex-wrap items-center justify-between gap-3" data-testid="replace-key-panel">
    <div class="min-w-0 flex-1 basis-56">
      <h3 class="text-sm font-medium text-gray-900 dark:text-white">{$_('accountSync.replace.title')}</h3>
      <p class="text-xs text-gray-600 dark:text-gray-400 mt-1">{$_('accountSync.replace.what')}</p>
    </div>
    <button
      type="button"
      on:click={() => act('replaceKey')}
      class="px-4 py-2 min-h-11 border border-gray-300 dark:border-gray-600 text-gray-700 dark:text-gray-200 hover:bg-gray-100 dark:hover:bg-gray-700 text-sm font-medium rounded-md transition-colors"
    >{$_('accountSync.replace.title')}…</button>
  </div>
{/if}
