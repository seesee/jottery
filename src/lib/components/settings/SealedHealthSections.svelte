<script lang="ts">
  /** What isn't in step in the synced account, and what can be done about each */
  import { _ } from 'svelte-i18n';
  import { fetchItemAgain, replaceItem, sealedHealth } from '../../services/sealedHealth';
  import type { UnverifiedItem } from '../../types';
  import ConfirmModal from '../ConfirmModal.svelte';

  export let onOpenNote: (noteId: string) => void = () => {};

  const nameOf = ({ kind, id }: { kind: string; id: string }) => `${kind}:${id}`;
  const short = (id: string) => `${id.slice(0, 8)}…`;
  let busy: string | undefined;
  /** What came of the last try. An item that is settled leaves the list, so this is said above it */
  let said: string | undefined;
  let toReplace: UnverifiedItem | null = null;

  async function run(item: UnverifiedItem, act: (item: UnverifiedItem) => Promise<string>) {
    busy = nameOf(item);
    said = undefined;
    try {
      said = await act(item);
    } catch (error) {
      console.error('[VaultHealth] Failed:', error);
      said = 'accountSync.health.notFetched';
    } finally {
      busy = undefined;
    }
  }

  function confirmReplace() {
    const item = toReplace;
    toReplace = null;
    if (item) run(item, replaceItem);
  }

  const BUTTON = 'px-3 py-1.5 text-xs font-medium rounded-md transition-colors disabled:opacity-50';
  const ROW = 'border border-amber-200 dark:border-amber-800 bg-amber-50 dark:bg-amber-900/20 rounded-md p-3 text-sm break-words';
</script>

<p class="text-sm mb-3 text-gray-700 dark:text-gray-300 empty:hidden" role="status">{said ? $_(said) : ''}</p>

{#if $sealedHealth.unverified.length > 0}
  <div class="mb-4" data-testid="vault-health-unverified">
    <h5 class="text-sm font-medium text-amber-800 dark:text-amber-200 mb-1">{$_('accountSync.health.unverifiedTitle')} ({$sealedHealth.unverified.length})</h5>
    <p class="text-xs text-gray-600 dark:text-gray-400 mb-2">{$_('accountSync.health.unverifiedHint')}</p>
    <ul class="space-y-2">
      {#each $sealedHealth.unverified as { item, title, noteId, reason, canReplace } (nameOf(item))}
        <li class={ROW}>
          <p>
            {$_(`accountSync.kind.${item.kind}`)}:
            {#if noteId}
              <button type="button" on:click={() => onOpenNote(noteId)} class="underline hover:no-underline text-blue-700 dark:text-blue-300">{title}</button>
            {:else}
              <span class="font-mono text-xs">{short(item.id)}</span>
            {/if}
          </p>
          <p class="text-xs mt-1">{$_(reason)}</p>
          <div class="flex flex-wrap gap-2 mt-2">
            <button type="button" disabled={busy !== undefined} on:click={() => run(item, fetchItemAgain)} class="{BUTTON} bg-blue-600 hover:bg-blue-700 text-white">
              {$_('accountSync.health.fetchAgain')}
            </button>
            {#if canReplace}
              <button type="button" disabled={busy !== undefined} on:click={() => { toReplace = item; }} class="{BUTTON} border border-current text-gray-800 dark:text-gray-100">
                {$_('accountSync.health.replace')}
              </button>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  </div>
{/if}

{#if $sealedHealth.held.length > 0}
  <div class="mb-4" data-testid="vault-health-held">
    <h5 class="text-sm font-medium text-amber-800 dark:text-amber-200 mb-1">{$_('accountSync.health.heldTitle')} ({$sealedHealth.held.reduce((sum, { rows }) => sum + rows.length, 0)})</h5>
    <p class="text-xs text-gray-600 dark:text-gray-400 mb-2">{$_('accountSync.health.heldHint')}</p>
    {#each $sealedHealth.held as { reason, rows } (reason)}
      <p class="text-xs font-medium mt-2 mb-1">{$_(reason)} ({rows.length})</p>
      <ul class="space-y-1">
        {#each rows as { item, title, noteId } (nameOf(item))}
          <li class={ROW}>
            {$_(`accountSync.kind.${item.kind}`)}:
            {#if noteId}
              <button type="button" on:click={() => onOpenNote(noteId)} class="underline hover:no-underline text-blue-700 dark:text-blue-300">{title}</button>
            {:else}
              <span class="font-mono text-xs">{short(item.id)}</span>
            {/if}
          </li>
        {/each}
      </ul>
    {/each}
  </div>
{/if}

{#if $sealedHealth.lost.length > 0}
  <div class="mb-4" data-testid="vault-health-lost">
    <h5 class="text-sm font-medium text-amber-800 dark:text-amber-200 mb-1">{$_('accountSync.health.lostTitle')} ({$sealedHealth.lost.length})</h5>
    <p class="text-xs text-gray-600 dark:text-gray-400 mb-2">{$_('accountSync.health.lostHint')}</p>
    <ul class="space-y-1">
      {#each $sealedHealth.lost as { id, title } (id)}
        <li class={ROW}>
          {#if title !== undefined}
            <button type="button" on:click={() => onOpenNote(id)} class="underline hover:no-underline text-blue-700 dark:text-blue-300">{title}</button>
          {:else}
            <span class="font-mono text-xs">{short(id)}</span>
          {/if}
        </li>
      {/each}
    </ul>
  </div>
{/if}

{#if $sealedHealth.more > 0}
  <p class="text-sm mb-4 text-gray-700 dark:text-gray-300">{$_('accountSync.health.more', { values: { count: $sealedHealth.more } })}</p>
{/if}

<ConfirmModal
  show={toReplace !== null}
  title={$_('accountSync.health.replaceTitle')}
  message={$_('accountSync.health.replaceMessage')}
  confirmText={$_('accountSync.health.replace')}
  cancelText={$_('common.cancel')}
  onConfirm={confirmReplace}
  onCancel={() => { toReplace = null; }}
/>
