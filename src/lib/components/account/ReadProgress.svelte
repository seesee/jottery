<script lang="ts">
  /** How far the reading of an account is, as a bar and in numbers. In the slot, what else is counted */
  import { _ } from 'svelte-i18n';
  import { quarterOf } from '../../services/accountScreens';

  export let label: string;
  export let progress: { read: number; of?: number } | undefined;

  $: percent = progress?.of ? Math.min(100, 100 * progress.read / progress.of) : undefined;
  $: quarter = quarterOf(progress);
</script>

<div
  role="progressbar" aria-label={label} aria-valuemin="0" aria-valuemax="100" aria-valuenow={percent === undefined ? undefined : Math.round(percent)}
  class="h-2 rounded-full bg-gray-200 dark:bg-gray-700 overflow-hidden"
>
  <div class="h-full bg-blue-600 dark:bg-blue-400 transition-all {percent === undefined ? 'animate-pulse' : ''}" style="width: {percent ?? 100}%"></div>
</div>
<ul class="text-sm flex flex-wrap gap-x-4 gap-y-1 tabular-nums" data-testid="move-progress">
  {#if !progress}
    <li>{$_('accountSync.move.starting')}</li>
  {:else}
    <li>{progress.of ? $_('accountSync.move.readOf', { values: { read: Math.min(progress.read, progress.of), of: progress.of } }) : $_('accountSync.move.read', { values: { read: progress.read } })}</li>
    <slot />
  {/if}
</ul>
<p class="sr-only" role="status">{quarter === undefined ? '' : $_('accountSync.move.progress', { values: { percent: quarter } })}</p>
