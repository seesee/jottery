<script lang="ts">
  /** What can't be converted, by what becomes of it. New ones are named as such, not only coloured */
  import { _ } from 'svelte-i18n';
  import { groupsOf } from '../../services/accountScreens';
  import type { LeftItem, MovePurpose } from '../../services/sealedMove';
  import { shownName, TROUBLE_TEXTS } from '../../services/syncTexts';
  import { formatDate } from '../../utils/dateFormat';
  import ShownDate from './ShownDate.svelte';

  export let items: readonly LeftItem[];
  export let purpose: MovePurpose;
  export let fresh: ReadonlySet<string> | null;

  $: groups = groupsOf(items, purpose);
  const isDate = (date?: string) => date !== undefined && !Number.isNaN(Date.parse(date));
</script>

{#each groups as { fate, items: some } (fate)}
  <section>
    <h3 class="text-sm font-semibold text-gray-900 dark:text-white">{$_(`accountSync.left.${fate}`)} ({some.length})</h3>
    {#if fate === 'copy' || fate === 'oldOnly' || fate === 'lost'}
      <p class="text-sm mb-2">{$_(`accountSync.left.${fate}Hint`)}</p>
    {/if}
    <ul class="mt-1 border border-gray-200 dark:border-gray-700 rounded-lg divide-y divide-gray-200 dark:divide-gray-700 max-h-60 overflow-y-auto">
      {#each some as item (item.name)}
        <li class="p-3 text-sm">
          <p class="font-medium text-gray-900 dark:text-white">
            {#if fresh?.has(item.name)}
              <span class="mr-1 px-1.5 py-0.5 rounded text-xs bg-amber-200 dark:bg-amber-700 text-amber-900 dark:text-amber-50">{$_('accountSync.left.new')}</span>
            {/if}
            {shownName(item.title ?? '') || $_('accountSync.left.untitled')}
          </p>
          <p class="text-xs mt-0.5">
            {$_(`accountSync.kind.${item.kind}`)}{#if isDate(item.date)}{' · '}<ShownDate date={formatDate(item.date!, { dateStyle: 'medium' })} />{/if}{#if item.hasEarlier}{' · '}{$_('accountSync.left.earlier')}{/if}
          </p>
          <p class="text-xs mt-0.5">{$_(TROUBLE_TEXTS[item.reason])}{#if item.copiedTo}{' · '}{$_('accountSync.left.copied')}{/if}</p>
        </li>
      {/each}
    </ul>
  </section>
{/each}
