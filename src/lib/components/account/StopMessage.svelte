<script lang="ts">
  /** Why it stopped, and that the notes are safe */
  import { _ } from 'svelte-i18n';
  import { stopText, type AnyStop } from '../../services/syncTexts';

  export let reason: AnyStop;
  export let isTitled = true;
  $: ({ title, body } = stopText(reason));
</script>

<div class="bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 rounded-lg p-3 text-sm text-amber-900 dark:text-amber-100" role="alert">
  {#if isTitled}<p class="font-medium">{$_(title)}</p>{/if}
  <p>{$_(body)} {$_('accountSync.safe')}</p>
</div>
