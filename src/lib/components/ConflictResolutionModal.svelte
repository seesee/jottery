<script lang="ts">
  import { get } from 'svelte/store';
  import { _ } from 'svelte-i18n';
  import { ConflictChangedError } from '../errors';
  import { conflictService, cryptoService, keyManager, decryptJSON } from '../services';
  import type { ConflictInfo } from '../services/conflictService';
  import { formatDate } from '../utils/dateFormat';
  import { toast } from '../utils/toast.svelte';
  import { modal, createBackdropHandler } from '../actions';

  // Helper to get formatted date synchronously. A server's side that can't be read may have none, and still has to be shown
  function getFormattedDate(date: string | undefined, options: Intl.DateTimeFormatOptions) {
    return Number.isNaN(Date.parse(date ?? '')) ? '' : get(formatDate(date!, options));
  }

  export let show: boolean = false;
  export let noteId: string | undefined = undefined;
  export let onClose: () => void;
  export let onResolved: () => void;

  let loading = false;

  $: backdropHandler = createBackdropHandler(onClose);
  let resolving = false;
  let conflictInfo: ConflictInfo | null = null;
  let localContent: string = '';
  let localTags: string[] = [];

  async function loadConflict() {
    if (!noteId) return;

    loading = true;
    conflictInfo = null;
    try {
      conflictInfo = await conflictService.getConflictInfo(noteId);
      if (conflictInfo) {
        // Decrypt local content
        const masterKey = keyManager.getMasterKey();
        if (!masterKey) throw new Error('Application is locked');

        try {
          const encryptedContent = JSON.parse(conflictInfo.localNote.content);
          localContent = await cryptoService.decryptText(encryptedContent, masterKey.key);
        } catch {
          // Never show the stored value in place of the note
          localContent = $_('conflict.localUnreadable');
        }

        // Decrypt local tags
        if (conflictInfo.localNote.tags.length > 0 && conflictInfo.localNote.tags[0]) {
          try {
            const encryptedTags = JSON.parse(conflictInfo.localNote.tags[0]);
            localTags = await decryptJSON(encryptedTags, masterKey.key);
          } catch {
            localTags = [];
          }
        }
      }
    } catch (error) {
      console.error('Failed to load conflict:', error);
      toast.error($_('conflict.loadFailed'));
    } finally {
      loading = false;
    }
  }

  /** If the server's side is another one by now, nothing was settled: show that one instead */
  async function showFailure(error: unknown) {
    console.error('Failed to resolve conflict:', error);
    if (!(error instanceof ConflictChangedError)) {
      toast.error($_('conflict.resolveFailed'));
      return;
    }
    await loadConflict();
    toast.error($_(conflictInfo ? 'accountSync.conflict.changed' : 'accountSync.conflict.over'));
    if (!loading && !conflictInfo) {
      // It is over
      onResolved();
      onClose();
    }
  }

  async function handleKeepMine() {
    if (!noteId) return;
    resolving = true;
    try {
      await conflictService.resolveKeepMine(noteId, conflictInfo?.side);
      toast.success($_('conflict.resolved'));
      onResolved();
      onClose();
    } catch (error) {
      await showFailure(error);
    } finally {
      resolving = false;
    }
  }

  async function handleKeepServer() {
    if (!noteId) return;
    resolving = true;
    try {
      await conflictService.resolveKeepServer(noteId, conflictInfo?.side);
      toast.success($_('conflict.resolved'));
      onResolved();
      onClose();
    } catch (error) {
      await showFailure(error);
    } finally {
      resolving = false;
    }
  }

  async function handleKeepBothDrawings() {
    if (!noteId) return;
    resolving = true;
    try {
      await conflictService.resolveKeepBothDrawings(noteId, conflictInfo?.side);
      toast.success($_('conflict.resolved'));
      onResolved();
      onClose();
    } catch (error) {
      await showFailure(error);
    } finally {
      resolving = false;
    }
  }

  async function handleKeepBoth() {
    if (!noteId) return;
    resolving = true;
    try {
      const copyId = await conflictService.resolveKeepBoth(noteId, conflictInfo?.side);
      toast.success($_(copyId === noteId ? 'conflict.resolved' : 'conflict.resolvedBoth'));
      onResolved();
      onClose();
    } catch (error) {
      await showFailure(error);
    } finally {
      resolving = false;
    }
  }

  /** A held-down key or a double tap mustn't answer for a side that has only just come up */
  const once = (answer: () => void) => (event: MouseEvent) => { if (event.detail <= 1) answer(); };
  function ignoreHeldKey(event: KeyboardEvent) {
    if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
  }

  $: isDeletion = conflictInfo?.isServerDeletion ?? false;
  // A server copy that won't decrypt can't be trusted, so only Keep Mine is offered. A deletion has none
  $: serverReadable = conflictInfo?.serverContent !== null || conflictInfo.isServerDeletion;

  $: if (show && noteId) {
    loadConflict();
  }

  // Get first line as title
  function getTitle(content: string): string {
    const firstLine = content.split('\n')[0];
    return firstLine.length > 50 ? firstLine.substring(0, 50) + '...' : firstLine;
  }
</script>

{#if show}
  <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 overflow-hidden"
    on:click={backdropHandler}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    use:modal={{ onEscape: onClose }}
  >
    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
    <div
      class="bg-white dark:bg-gray-800 rounded-lg shadow-xl w-full max-w-6xl max-h-[90vh] flex flex-col mx-4 overflow-y-auto tablet:overflow-hidden"
      on:click|stopPropagation
      role="document"
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-4 tablet:px-6 py-4 border-b border-gray-200 dark:border-gray-700">
        <div>
          <h2 class="text-xl font-semibold text-gray-900 dark:text-gray-100">
            {$_('conflict.title')}
          </h2>
          {#if conflictInfo}
            <p class="text-sm text-gray-500 dark:text-gray-400 mt-1">
              {getTitle(localContent)}
            </p>
          {/if}
        </div>
        <button
          on:click={onClose}
          class="p-2 text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 rounded-md hover:bg-gray-100 dark:hover:bg-gray-700"
          aria-label={$_('common.close')}
        >
          <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
          </svg>
        </button>
      </div>

      <!-- Content -->
      <!-- In a small window there is no room for both sides between a title and buttons that stay: all of it scrolls -->
      <div class="flex-none tablet:flex-1 tablet:overflow-hidden p-4 tablet:p-6 flex flex-col min-h-0">
        {#if loading}
          <div class="flex items-center justify-center h-full">
            <div class="animate-spin rounded-full h-8 w-8 border-b-2 border-blue-600"></div>
          </div>
        {:else if conflictInfo}
          <!-- Timestamp comparison -->
          <div class="mb-4 p-3 bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-700 rounded-lg">
            <div class="flex items-center gap-2 text-amber-700 dark:text-amber-400">
              <svg class="w-5 h-5 flex-shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z" />
              </svg>
              <span class="text-sm font-medium">{$_('conflict.description')}</span>
            </div>
            <div class="mt-2 grid tablet:grid-cols-2 gap-2 tablet:gap-4 text-sm">
              <div>
                <span class="text-gray-600 dark:text-gray-400">{$_('conflict.yourVersion')}:</span>
                <span class="font-medium text-gray-900 dark:text-gray-100 ml-1">
                  {getFormattedDate(conflictInfo.localNote.modifiedAt, { dateStyle: 'medium', timeStyle: 'short' })}
                </span>
              </div>
              <div>
                <span class="text-gray-600 dark:text-gray-400">{$_('conflict.serverVersion')}:</span>
                <span class="font-medium text-gray-900 dark:text-gray-100 ml-1">
                  {getFormattedDate(conflictInfo.serverModifiedAt, { dateStyle: 'medium', timeStyle: 'short' })}
                </span>
              </div>
            </div>
          </div>

          <!-- Common Ancestor (if available for 3-way merge) -->
          {#if conflictInfo.ancestorContent}
            <div class="mb-4 border border-gray-200 dark:border-gray-700 rounded-lg overflow-hidden">
              <div class="bg-gray-50 dark:bg-gray-800/50 px-4 py-2 border-b border-gray-200 dark:border-gray-700">
                <div class="flex items-center gap-2">
                  <svg class="w-4 h-4 text-gray-500" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M19 11H5m14 0a2 2 0 012 2v6a2 2 0 01-2 2H5a2 2 0 01-2-2v-6a2 2 0 012-2m14 0V9a2 2 0 00-2-2M5 11V9a2 2 0 012-2m0 0V5a2 2 0 012-2h6a2 2 0 012 2v2M7 7h10" />
                  </svg>
                  <h3 class="font-medium text-gray-600 dark:text-gray-400">{$_('conflict.commonAncestor')}</h3>
                </div>
                <p class="text-xs text-gray-500 dark:text-gray-500 mt-1">{$_('conflict.ancestorDescription')}</p>
                {#if conflictInfo.ancestorTags && conflictInfo.ancestorTags.length > 0}
                  <div class="flex flex-wrap gap-1 mt-2">
                    {#each conflictInfo.ancestorTags as tag}
                      <span class="px-2 py-0.5 text-xs bg-gray-100 dark:bg-gray-700 text-gray-600 dark:text-gray-400 rounded">#{tag}</span>
                    {/each}
                  </div>
                {/if}
              </div>
              <div class="max-h-32 overflow-auto p-4 font-mono text-xs whitespace-pre-wrap text-gray-500 dark:text-gray-500 bg-gray-50/50 dark:bg-gray-800/30">
                {conflictInfo.ancestorContent}
              </div>
            </div>
          {/if}

          <!-- Side-by-side comparison -->
          <div class="grid tablet:grid-cols-2 gap-4 flex-1 min-h-0">
            <!-- Local version -->
            <div class="flex flex-col border border-gray-200 dark:border-gray-700 rounded-lg overflow-hidden min-h-0">
              <div class="bg-blue-50 dark:bg-blue-900/20 px-4 py-2 border-b border-gray-200 dark:border-gray-700">
                <h3 class="font-medium text-blue-700 dark:text-blue-400">{$_('conflict.yourVersion')}</h3>
                {#if localTags.length > 0}
                  <div class="flex flex-wrap gap-1 mt-1">
                    {#each localTags as tag}
                      <span class="px-2 py-0.5 text-xs bg-blue-100 dark:bg-blue-800 text-blue-700 dark:text-blue-300 rounded">#{tag}</span>
                    {/each}
                  </div>
                {/if}
              </div>
              <div class="flex-1 max-h-[50vh] tablet:max-h-none overflow-auto p-4 font-mono text-sm whitespace-pre-wrap text-gray-700 dark:text-gray-300">
                {localContent}
              </div>
            </div>

            <!-- Server version -->
            <div class="flex flex-col border border-gray-200 dark:border-gray-700 rounded-lg overflow-hidden min-h-0">
              <div class="bg-purple-50 dark:bg-purple-900/20 px-4 py-2 border-b border-gray-200 dark:border-gray-700">
                <h3 class="font-medium text-purple-700 dark:text-purple-400">{$_('conflict.serverVersion')}</h3>
                {#if conflictInfo.serverTags.length > 0}
                  <div class="flex flex-wrap gap-1 mt-1">
                    {#each conflictInfo.serverTags as tag}
                      <span class="px-2 py-0.5 text-xs bg-purple-100 dark:bg-purple-800 text-purple-700 dark:text-purple-300 rounded">#{tag}</span>
                    {/each}
                  </div>
                {/if}
              </div>
              {#if isDeletion}
                <div class="flex-1 max-h-[50vh] tablet:max-h-none overflow-auto p-4 text-sm text-gray-700 dark:text-gray-300" data-testid="conflict-server-deleted">
                  {$_('accountSync.conflict.deleted')}
                </div>
              {:else if serverReadable}
                <div class="flex-1 max-h-[50vh] tablet:max-h-none overflow-auto p-4 font-mono text-sm whitespace-pre-wrap text-gray-700 dark:text-gray-300">
                  {conflictInfo.serverContent}
                </div>
              {:else}
                <div class="flex-1 max-h-[50vh] tablet:max-h-none overflow-auto p-4 text-sm text-red-700 dark:text-red-300" data-testid="conflict-server-unreadable">
                  {$_('conflict.serverUnreadable')}
                </div>
              {/if}
            </div>
          </div>
        {:else}
          <div class="flex items-center justify-center h-full text-gray-500">
            {$_('conflict.noConflict')}
          </div>
        {/if}
      </div>

      <!-- Footer with actions -->
      <div class="px-4 tablet:px-6 py-4 border-t border-gray-200 dark:border-gray-700 bg-gray-50 dark:bg-gray-800/50">
        <div class="flex flex-wrap items-center justify-between gap-4">
          <div class="text-sm text-gray-600 dark:text-gray-400">
            <p>{$_('conflict.chooseAction')}</p>
            {#if conflictInfo?.offersBothDrawings}
              <p id="keep-both-drawings-description" class="mt-1 text-xs">
                <span class="font-medium">{$_('conflict.keepBothDrawings')}:</span>
                {$_('conflict.keepBothDrawingsDescription')}
              </p>
            {/if}
          </div>
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="flex flex-wrap gap-2" on:keydown={ignoreHeldKey}>
            <button
              on:click={once(handleKeepMine)}
              disabled={resolving || loading || !conflictInfo}
              class="px-4 py-2 bg-blue-600 text-white rounded-md hover:bg-blue-700 disabled:opacity-50 disabled:cursor-not-allowed transition-colors text-sm font-medium"
            >
              {$_('conflict.keepMine')}
            </button>
            {#if !conflictInfo || serverReadable}
            <button
              on:click={once(handleKeepServer)}
              disabled={resolving || loading || !conflictInfo}
              class="px-4 py-2 bg-purple-600 text-white rounded-md hover:bg-purple-700 disabled:opacity-50 disabled:cursor-not-allowed transition-colors text-sm font-medium"
            >
              {$_(isDeletion ? 'accountSync.conflict.acceptDeletion' : 'conflict.keepServer')}
            </button>
            {/if}
            {#if conflictInfo?.offersBothDrawings}
              <button
                on:click={once(handleKeepBothDrawings)}
                disabled={resolving || loading}
                aria-describedby="keep-both-drawings-description"
                data-testid="btn-keep-both-drawings"
                class="px-4 py-2 bg-green-700 text-white rounded-md hover:bg-green-800 disabled:opacity-50 disabled:cursor-not-allowed transition-colors text-sm font-medium"
              >
                {$_('conflict.keepBothDrawings')}
              </button>
            {/if}
            {#if !conflictInfo || (serverReadable && !isDeletion)}
            <button
              on:click={once(handleKeepBoth)}
              disabled={resolving || loading || !conflictInfo}
              class="px-4 py-2 bg-gray-600 text-white rounded-md hover:bg-gray-700 disabled:opacity-50 disabled:cursor-not-allowed transition-colors text-sm font-medium"
            >
              {$_('conflict.keepBoth')}
            </button>
            {/if}
            <button
              on:click={onClose}
              disabled={resolving}
              class="px-4 py-2 text-gray-700 dark:text-gray-300 bg-gray-200 dark:bg-gray-700 rounded-md hover:bg-gray-300 dark:hover:bg-gray-600 disabled:opacity-50 transition-colors text-sm font-medium"
            >
              {$_('common.cancel')}
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
{/if}
