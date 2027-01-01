<script lang="ts">
  /** In a note whose changes stay on this device */
  import { _ } from 'svelte-i18n';
  import { act } from '../../services/accountScreens';
  import { unsentNotes } from '../../services/sealedHealth';

  export let noteId: string | undefined;
</script>

{#if noteId && $unsentNotes.has(noteId)}
  <div class="bg-amber-100 dark:bg-amber-900/30 border-b border-amber-200 dark:border-amber-700 px-4 py-2 text-sm text-amber-900 dark:text-amber-100 flex flex-wrap items-center justify-between gap-2" role="status" data-testid="unsent-notice">
    <span class="min-w-0 flex-1 basis-56">{$_('accountSync.note.unsent')}</span>
    <button type="button" on:click={() => act('health')} class="px-3 py-1.5 text-xs font-medium bg-blue-600 hover:bg-blue-700 text-white rounded transition-colors">{$_('accountSync.note.settle')}</button>
  </div>
{/if}
