<script lang="ts">
  import { get } from 'svelte/store';
  import { onMount, onDestroy } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { versionRepository, noteRepository, noteService, cryptoService, keyManager } from '../services';
  import { isKeyedByNumber } from '../services/versionRepository';
  import { decryptTags } from '../services/tagConversionService';
  import type { DecryptedNoteVersion, NoteVersion } from '../types';
  import { formatDate } from '../utils/dateFormat';
  import { DRAWING_LANGUAGE } from '../utils/drawingNote';
  import ConfirmModal from './ConfirmModal.svelte';
  import VersionMarkdownView from './VersionMarkdownView.svelte';
  import VersionPagesView from './VersionPagesView.svelte';
  import { VersionAttachmentsMissingError } from '../errors';
  import { toast } from '../utils/toast.svelte';
  import { modal, createBackdropHandler } from '../actions';
  import { getColorHex, getTagColor } from '../services/colorService';

  // Helper to get formatted date synchronously (for use in templates)
  function getFormattedDate(date: string, options: Intl.DateTimeFormatOptions) {
    return get(formatDate(date, options));
  }

  export let show: boolean = false;
  export let noteId: string | undefined = undefined;
  export let currentVersion: number | undefined = undefined;
  export let onClose: () => void;
  /** Called once a version has been restored to this note, before the modal closes */
  export let onRestored: ((noteId: string) => Promise<void>) | undefined = undefined;
  export let readOnly: boolean = false;

  let versions: DecryptedNoteVersion[] = [];
  let loading = false;
  let selectedVersion: DecryptedNoteVersion | null = null;
  let showRestoreConfirm = false;
  /** By its own id: two versions can have one number */
  let versionToRestore: string | null = null;
  /** The stored note's hash or token, which tells versions with its number apart */
  let currentHash: string | undefined;
  let restoring = false;
  /** How a version is shown that can be shown in either way */
  let form: 'preview' | 'text' = 'preview';
  /** Whether a page of a drawing fills the view */
  let isPageOpen = false;
  let pagesView: VersionPagesView | undefined;
  /** The files asked of the server since the history was opened, each only once */
  let asked = new Set<string>();

  // Theme detection using DOM class check
  let currentTheme: 'light' | 'dark' = 'light';
  let themeObserver: MutationObserver | null = null;

  onMount(() => {
    const updateTheme = () => {
      currentTheme = document.documentElement.classList.contains('dark') ? 'dark' : 'light';
    };
    updateTheme();
    themeObserver = new MutationObserver(updateTheme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class'],
    });
  });

  onDestroy(() => {
    if (themeObserver) {
      themeObserver.disconnect();
      themeObserver = null;
    }
  });

  // Helper function to get tag color (reactive to currentTheme)
  $: getTagBackgroundColor = (tag: string): string | undefined => {
    const tagColorName = getTagColor(tag);
    return tagColorName ? getColorHex(tagColorName, currentTheme) : undefined;
  };

  async function decryptVersion(version: NoteVersion): Promise<DecryptedNoteVersion> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) throw new Error('Application is locked');

    const encryptedContent = JSON.parse(version.content);
    const content = await cryptoService.decryptText(encryptedContent, masterKey.key);

    const tags = await decryptTags(version.tags, masterKey.key);

    return {
      ...version,
      content,
      tags,
      characterCount: content.length
    };
  }

  async function loadVersions() {
    if (!noteId) return;

    loading = true;
    try {
      const encryptedVersions = await versionRepository.getVersionsForNote(noteId);
      const results = await Promise.allSettled(encryptedVersions.map(v => decryptVersion(v)));
      versions = [];
      for (const result of results) {
        if (result.status === 'fulfilled') {
          versions.push(result.value);
        } else {
          console.error('[VersionHistory] Skipping undecryptable version:', result.reason);
        }
      }
      currentHash = (await noteRepository.getById(noteId))?.contentHash;
      // Auto-select the first (newest) version
      if (versions.length > 0) {
        selectedVersion = versions[0];
      }
    } catch (error) {
      console.error('Failed to load versions:', error);
    } finally {
      loading = false;
    }
  }

  function handleSelectVersion(version: DecryptedNoteVersion) {
    selectedVersion = version;
  }

  function handleRestoreClick() {
    if (!selectedVersion) return;
    versionToRestore = selectedVersion.versionKey;
    showRestoreConfirm = true;
  }

  async function confirmRestore() {
    showRestoreConfirm = false;
    if (versionToRestore === null || !noteId || restoring) return;

    // This can take a while, and the modal may be showing another note's history by then
    const restoringId = noteId;
    const versionKey = versionToRestore;
    versionToRestore = null;
    restoring = true;

    try {
      await noteService.restoreNoteVersion(restoringId, versionKey);
      await onRestored?.(restoringId);
      if (noteId === restoringId) onClose();
    } catch (error) {
      console.error('Failed to restore version:', error);
      if (error instanceof VersionAttachmentsMissingError) {
        const key = error.reason === 'unreachable' ? 'attachmentsUnreachable' : 'attachmentsMissing';
        toast.error($_(`versionHistory.${key}`, { values: { count: error.count } }));
        return;
      }
      toast.error($_('versionHistory.restoreFailed', { values: { error: error instanceof Error ? error.message : String(error) } }));
    } finally {
      restoring = false;
    }
  }

  $: backdropHandler = createBackdropHandler(onClose);

  // Handle escape - only close if no child modal is open
  function handleEscape() {
    if (showRestoreConfirm) return;
    // Wherever the focus is, as a click on a picture takes it out of the page
    if (isPageShown) void pagesView?.closePage();
    else onClose();
  }

  /** The reasons that any client gives (docs/backup-format.md). Another reads as "Saved". */
  const REASONS = new Map([
    ['sync', 'synced'],
    ['manual-sync', 'saved'],
    ['pre-replace', 'beforeDrawingChange'],
    ['pre-overwrite', 'beforeOverwrite'],
    ['pre-restore', 'beforeRestore'],
    ['sync-conflict-resolved', 'afterConflict'],
    ['conflict', 'afterConflict'],
  ]);

  function formatReason(reason: string): string {
    return $_(`versionHistory.reason.${REASONS.get(reason) ?? 'saved'}`);
  }

  $: isDrawing = selectedVersion?.syntaxLanguage === DRAWING_LANGUAGE;
  $: isPageShown = isDrawing && form === 'preview' && isPageOpen;
  $: hasPreview = isDrawing || selectedVersion?.syntaxLanguage === 'markdown';
  // The one shown next below, whatever the order
  $: versionBefore = selectedVersion ? versions[versions.indexOf(selectedVersion) + 1] : undefined;

  $: withCurrentNumber = versions.filter(({ version }) => version === currentVersion);
  // Devices choose numbers by themselves in a sealed account, so another's can have the note's
  $: currentKey = (withCurrentNumber.length === 1 && isKeyedByNumber(withCurrentNumber[0])
    ? withCurrentNumber[0]
    : withCurrentNumber.find(({ contentHash }) => contentHash !== undefined && contentHash === currentHash))?.versionKey;

  // Load versions when modal opens or noteId changes
  $: if (show && noteId) {
    form = 'preview';
    selectedVersion = null;
    isPageOpen = false;
    asked = new Set();
    loadVersions();
  }

  // Reactive date formatting stores for selected version
  $: selectedVersionCreatedAt = selectedVersion ? formatDate(selectedVersion.createdAt, { month: 'short', day: 'numeric', year: 'numeric', hour: '2-digit', minute: '2-digit' }) : null;
  $: selectedVersionSyncedAt = selectedVersion ? formatDate(selectedVersion.syncedAt, { month: 'short', day: 'numeric', year: 'numeric', hour: '2-digit', minute: '2-digit' }) : null;
</script>

{#if show}
  <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
  <div
    class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-0 tablet:p-4"
    on:click={backdropHandler}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    use:modal={{ onEscape: handleEscape }}
  >
    <div class="bg-white dark:bg-gray-800 w-full h-full {isDrawing && form === 'preview' ? 'tablet:h-[90vh]' : 'tablet:h-auto'} tablet:max-w-6xl tablet:rounded-lg shadow-xl tablet:max-h-[90vh] flex flex-col">
      <!-- Header -->
      <div class="border-b border-gray-200 dark:border-gray-700 p-4 flex items-center justify-between flex-shrink-0">
        <h2 class="text-xl font-bold text-gray-900 dark:text-white">{$_('versionHistory.title')}</h2>
        <button
          on:click={onClose}
          class="min-h-11 min-w-11 p-3 -m-2 active:bg-gray-100 dark:active:bg-gray-700 rounded-md transition-colors text-gray-500 dark:text-gray-400"
          aria-label={$_('versionHistory.closeLabel')}
        >
          ✕
        </button>
      </div>

      <!-- Content: Two-pane layout -->
      <!-- One above the other in a narrow window: see the styles -->
      <div class="panes {isPageShown ? 'with-page' : ''} flex-1 min-h-0 flex overflow-hidden">
        {#if loading}
          <div class="flex-1 flex items-center justify-center py-8">
            <div class="text-center">
              <div class="animate-spin rounded-full h-8 w-8 border-b-2 border-blue-600 mx-auto"></div>
              <p class="mt-2 text-gray-600 dark:text-gray-400">{$_('versionHistory.loading')}</p>
            </div>
          </div>
        {:else if versions.length === 0}
          <div class="flex-1 flex items-center justify-center py-8">
            <div class="text-center">
              <p class="text-lg text-gray-600 dark:text-gray-400">{$_('versionHistory.noVersions')}</p>
              <p class="text-sm text-gray-500 dark:text-gray-500 mt-1">{$_('versionHistory.versionsCreatedDuringSync')}</p>
            </div>
          </div>
        {:else}
          <!-- Left pane: Version list -->
          <div class="list w-64 border-r border-gray-200 dark:border-gray-700 overflow-y-auto flex-shrink-0">
            <div class="p-2">
              {#each versions as version (version.versionKey)}
                <button
                  on:click={() => handleSelectVersion(version)}
                  class="w-full text-left p-3 rounded-md mb-1 transition-colors {selectedVersion?.versionKey === version.versionKey ? 'bg-blue-50 dark:bg-blue-900/20 border border-blue-200 dark:border-blue-800' : 'hover:bg-gray-100 dark:hover:bg-gray-700'}"
                >
                  <div class="flex items-center justify-between">
                    <span class="font-medium text-gray-900 dark:text-gray-100">
                      v{version.version}
                      {#if currentKey === version.versionKey}
                        <span class="text-xs text-blue-600 dark:text-blue-400 ml-1">{$_('versionHistory.current')}</span>
                      {/if}
                    </span>
                  </div>
                  <div class="text-xs text-gray-600 dark:text-gray-400 mt-1">
                    {getFormattedDate(version.createdAt, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}
                  </div>
                  <div class="text-xs text-gray-500 dark:text-gray-500 mt-0.5">
                    {formatReason(version.reason)}
                  </div>
                </button>
              {/each}
            </div>
          </div>

          <!-- Right pane: Preview -->
          <div class="version flex-1 min-h-0 min-w-0 flex flex-col overflow-hidden" data-testid="version-pane">
            {#if selectedVersion}
              <!-- Where there is no height for all of it, it scrolls as a whole -->
              <div class="flex-1 min-h-0 p-4 flex flex-col overflow-y-auto">
                <div class="flex-1 flex flex-col space-y-4 min-h-80">
                  <!-- Metadata -->
                  <div class="bg-gray-50 dark:bg-gray-900 rounded-md p-3 text-sm flex-shrink-0" class:hidden={isPageShown}>
                    <div class="grid grid-cols-2 gap-2">
                      <div>
                        <span class="text-gray-600 dark:text-gray-400">{$_('versionHistory.version')}</span>
                        <span class="ml-2 font-medium text-gray-900 dark:text-gray-100">v{selectedVersion.version}</span>
                      </div>
                      <div>
                        <span class="text-gray-600 dark:text-gray-400">{$_('versionHistory.characters')}</span>
                        <span class="ml-2 font-medium text-gray-900 dark:text-gray-100">{selectedVersion.characterCount?.toLocaleString() || 0}</span>
                      </div>
                      <div>
                        <span class="text-gray-600 dark:text-gray-400">{$_('versionHistory.created')}</span>
                        <span class="ml-2 font-medium text-gray-900 dark:text-gray-100">
                          {selectedVersionCreatedAt ? $selectedVersionCreatedAt : ''}
                        </span>
                      </div>
                      <div>
                        <span class="text-gray-600 dark:text-gray-400">{$_('versionHistory.synced')}</span>
                        <span class="ml-2 font-medium text-gray-900 dark:text-gray-100">
                          {selectedVersionSyncedAt ? $selectedVersionSyncedAt : ''}
                        </span>
                      </div>
                    </div>
                    {#if selectedVersion.tags.length > 0}
                      <div class="mt-2 pt-2 border-t border-gray-200 dark:border-gray-700">
                        <span class="text-gray-600 dark:text-gray-400">{$_('versionHistory.tags')}</span>
                        <div class="flex gap-1 mt-1 flex-wrap">
                          {#each selectedVersion.tags as tag}
                            {@const tagBgColor = getTagBackgroundColor(tag)}
                            <span
                              class="px-2 py-0.5 rounded text-xs {tagBgColor ? '' : 'bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-300'}"
                              style:background-color={tagBgColor}
                            >
                              #{tag}
                            </span>
                          {/each}
                        </div>
                      </div>
                    {/if}
                  </div>

                  <!-- Content Preview -->
                  <div class="shown flex-1 flex flex-col min-h-0">
                    <div class="mb-2 flex-wrap items-center justify-between gap-2 {isPageShown ? 'hidden' : 'flex'}">
                      <h3 class="text-sm font-medium text-gray-700 dark:text-gray-300">{$_('versionHistory.contentPreview')}</h3>
                      {#if hasPreview}
                        <div class="flex rounded-md border border-gray-300 p-0.5 dark:border-gray-600" role="group" aria-label={$_('versionHistory.showAs')}>
                          {#each ['preview', 'text'] as const as option (option)}
                            <button
                              type="button"
                              class="min-h-9 rounded px-3 text-sm transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 {form === option ? 'bg-blue-600 text-white' : 'text-gray-700 hover:bg-gray-100 dark:text-gray-300 dark:hover:bg-gray-700'}"
                              aria-pressed={form === option}
                              on:click={() => (form = option)}
                            >
                              {$_(`versionHistory.${option}`)}
                            </button>
                          {/each}
                        </div>
                      {/if}
                    </div>
                    <div class="bg-gray-50 dark:bg-gray-900 rounded-md {isPageShown ? '' : 'p-3'} overflow-y-auto flex-1 text-gray-900 dark:text-gray-100" data-testid="version-content">
                      {#if hasPreview && form === 'preview'}
                        <!-- Another one for another version, which also stops what this one waits for -->
                        {#key selectedVersion.versionKey}
                          {#if isDrawing}
                            <VersionPagesView bind:this={pagesView} content={selectedVersion.content} before={versionBefore?.content ?? null} attachments={selectedVersion.attachments ?? []} session={asked} bind:isPageOpen />
                          {:else}
                            <VersionMarkdownView content={selectedVersion.content} attachments={selectedVersion.attachments ?? []} session={asked} />
                          {/if}
                        {/key}
                      {:else}
                        <pre class="whitespace-pre-wrap text-sm text-gray-900 dark:text-gray-100 font-mono">{selectedVersion.content}</pre>
                      {/if}
                    </div>
                  </div>
                </div>
              </div>
            {:else}
              <div class="flex-1 flex items-center justify-center">
                <p class="text-gray-500 dark:text-gray-400">{$_('versionHistory.selectToPreview')}</p>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <!-- Footer -->
      {#if versions.length > 0}
        <div class="border-t border-gray-200 dark:border-gray-700 p-4 flex justify-end gap-3 flex-shrink-0">
          <button
            on:click={onClose}
            class="px-4 py-2.5 min-h-11 text-gray-700 dark:text-gray-300 active:bg-gray-100 dark:active:bg-gray-700 rounded-md transition-colors"
          >
            {$_('common.close')}
          </button>
          {#if !readOnly && selectedVersion && selectedVersion.versionKey !== currentKey}
            <button
              on:click={handleRestoreClick}
              disabled={restoring}
              aria-busy={restoring}
              class="px-4 py-2.5 min-h-11 inline-flex items-center gap-2 bg-blue-600 active:bg-blue-700 text-white font-medium rounded-md transition-colors disabled:opacity-60 disabled:cursor-not-allowed"
            >
              {#if restoring}
                <span class="animate-spin rounded-full h-4 w-4 border-b-2 border-white" aria-hidden="true"></span>
              {/if}
              {$_('versionHistory.restoreButton')}
            </button>
          {/if}
        </div>
      {/if}
    </div>
  </div>

  <!-- Restore Confirmation Modal -->
  <ConfirmModal
    show={showRestoreConfirm}
    title={$_('versionHistory.restoreConfirm.title')}
    message={$_('versionHistory.restoreConfirm.message')}
    confirmText={$_('versionHistory.restoreConfirm.confirmButton')}
    cancelText={$_('common.cancel')}
    confirmClass="bg-blue-600 hover:bg-blue-700"
    onConfirm={confirmRestore}
    onCancel={() => {
      showRestoreConfirm = false;
      versionToRestore = null;
    }}
  />
{/if}

<style>
  /* Not wide enough for both, or for both to be of use where there is height for them */
  @media (max-width: 559px), (max-width: 767px) and (min-height: 500px) {
    .panes {
      flex-direction: column;
    }

    .list {
      width: auto;
      max-height: 9rem;
      border-right-width: 0;
      border-bottom-width: 1px;
    }

    /* An opened page needs the room */
    .with-page .list {
      display: none;
    }
  }

  /* However many tags there are, and however large the window, at least 10rem for the
     version itself, below its heading */
  .shown {
    min-height: 13.25rem;
  }

  .shown > :last-child {
    min-height: 10rem;
  }

  /* Neither wide nor high: all of it scrolls, the list as well */
  @media (max-width: 559px) and (max-height: 499px) {
    .panes {
      overflow-y: auto;
    }

    .version {
      flex: none;
      overflow: visible;
    }
  }
</style>
