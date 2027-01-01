<script lang="ts">
  /** One thing about the account, with what can be done about it */
  import { _ } from 'svelte-i18n';
  import { act, type Card } from '../../services/accountScreens';

  export let card: Card;
  /** Across the top of the app, and not in the settings */
  export let isBanner = false;

  const LOOKS = {
    info: 'bg-blue-50 dark:bg-blue-900/30 border-blue-200 dark:border-blue-800 text-blue-900 dark:text-blue-100',
    warning: 'bg-amber-50 dark:bg-amber-900/30 border-amber-200 dark:border-amber-800 text-amber-900 dark:text-amber-100',
    good: 'bg-green-50 dark:bg-green-900/30 border-green-200 dark:border-green-800 text-green-900 dark:text-green-100',
  };
</script>

<div class="{LOOKS[card.tone]} {isBanner ? 'border-b px-4 py-3' : 'border rounded-lg p-3'}" data-testid="account-card-{card.id}">
  <div class="flex flex-wrap items-center justify-between gap-3 {isBanner ? 'max-w-5xl mx-auto' : ''}">
    <div class="min-w-0 flex-1 basis-64 break-words">
      <p class="text-sm font-medium">{$_(card.title.key, { values: card.title.values })}</p>
      {#each card.body as { key, values, isQuiet } (key)}
        <p class="text-sm mt-0.5 {isQuiet ? 'tabular-nums' : ''}" aria-live={isQuiet ? 'off' : undefined}>{$_(key, { values })}</p>
      {/each}
    </div>
    {#if card.deeds.length > 0}
      <div class="flex flex-wrap gap-2">
        {#each card.deeds as { deed, label }, index (deed)}
          <button
            type="button"
            on:click={() => act(deed)}
            class="px-3 py-2 min-h-11 text-sm font-medium rounded-md transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 {index === card.deeds.length - 1 ? 'bg-blue-600 hover:bg-blue-700 text-white' : 'border border-current hover:bg-black/5 dark:hover:bg-white/10'}"
          >{$_(label)}</button>
        {/each}
      </div>
    {/if}
  </div>
</div>
