<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { getColorHex, hexWithOpacity } from '../../services/colorService';
  import { DRAWING_LANGUAGE } from '../../utils/drawingNote';

  // State props
  export let pinned: boolean;
  export let archived: boolean;
  export let locked: boolean = false;
  export let language: string;
  export let showPreview: boolean;
  export let canPreview: boolean;
  export let attachmentCount: number;
  export let forceMobileLayout: boolean;
  export let isDraftMode: boolean;
  export let wordWrap: boolean;
  export let color: string | undefined = undefined;
  export let availableLanguages: Array<{id: string, name: string}>;
  export let readOnly: boolean = false;

  // Editor mode props
  export let editorMode: 'raw' | 'wysiwyg' = 'raw';
  export let onEditorModeChange: ((mode: 'raw' | 'wysiwyg') => void) | undefined = undefined;

  // Callback props
  export let onPin: () => void;
  export let onArchive: () => void;
  export let onLanguageChange: (e: Event) => void;
  export let onTogglePreview: () => void;
  export let onShowAttachments: () => void;
  export let onUndo: () => void;
  export let onRedo: () => void;
  export let onWordWrapToggle: () => void;
  export let onSetColor: () => void;
  export let onCopy: () => void;
  export let onCopyLink: (() => void) | undefined = undefined;
  export let onExport: () => void;
  export let onPrintPdf: () => void;
  export let onDuplicate: () => void;
  export let onShowInfo: () => void;
  export let onShowVersionHistory: () => void;
  export let onDelete: () => void;
  export let onClose: () => void;
  export let onBackToList: (() => void) | undefined = undefined;
  export let onLock: (() => void) | undefined = undefined;
  /** Undefined where a drawing can't be shown */
  export let onInsertDrawing: (() => void) | undefined = undefined;

  // Keyboard shortcuts (for tooltips)
  export let copyNoteShortcut: string | null = null;
  export let noteInfoShortcut: string | null = null;
  export let versionHistoryShortcut: string | null = null;

  /** Whether the note is one of text. The canvas has an undo of its own. */
  $: isText = language !== DRAWING_LANGUAGE;

  // Internal state
  let showMoreMenu = false;

  // Track current theme based on DOM class
  let currentTheme: 'light' | 'dark' = 'light';
  let themeObserver: MutationObserver | null = null;

  // Color preview and background
  $: colorPreviewHex = color ? getColorHex(color, currentTheme) : undefined;
  $: toolbarBackgroundColor = color ? hexWithOpacity(getColorHex(color, currentTheme), 0.3) : undefined;

  // Reference to menu container for click-outside detection
  let menuContainerRef: HTMLDivElement;

  // Handle click outside to close menu
  function handleClickOutside(event: MouseEvent) {
    if (showMoreMenu && menuContainerRef && !menuContainerRef.contains(event.target as Node)) {
      showMoreMenu = false;
    }
  }

  // Handle Escape key to close menu
  function handleKeydown(event: KeyboardEvent) {
    if (showMoreMenu && event.key === 'Escape') {
      showMoreMenu = false;
      event.preventDefault();
    }
  }

  onMount(() => {
    // Set up theme observer to watch for dark mode changes
    const updateTheme = () => {
      currentTheme = document.documentElement.classList.contains('dark') ? 'dark' : 'light';
    };

    // Initial check
    updateTheme();

    // Watch for theme changes
    themeObserver = new MutationObserver(updateTheme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class'],
    });

    // Add click-outside and keydown listeners for menu dismissal
    document.addEventListener('click', handleClickOutside);
    document.addEventListener('keydown', handleKeydown);
  });

  onDestroy(() => {
    if (themeObserver) {
      themeObserver.disconnect();
      themeObserver = null;
    }

    // Clean up event listeners
    document.removeEventListener('click', handleClickOutside);
    document.removeEventListener('keydown', handleKeydown);
  });

  function toggleMoreMenu() {
    showMoreMenu = !showMoreMenu;
  }

  // Wrapper functions that close menu before calling parent callbacks
  function handleUndoClick() {
    showMoreMenu = false;
    onUndo();
  }

  function handleRedoClick() {
    showMoreMenu = false;
    onRedo();
  }

  function handleWordWrapClick() {
    showMoreMenu = false;
    onWordWrapToggle();
  }

  function handleSetColorClick() {
    showMoreMenu = false;
    onSetColor();
  }

  function handleArchiveClick() {
    showMoreMenu = false;
    onArchive();
  }

  function handleCopyClick() {
    showMoreMenu = false;
    onCopy();
  }

  function handleCopyLinkClick() {
    showMoreMenu = false;
    onCopyLink?.();
  }

  function handleExportClick() {
    showMoreMenu = false;
    onExport();
  }

  function handlePrintPdfClick() {
    showMoreMenu = false;
    onPrintPdf();
  }

  function handleDuplicateClick() {
    showMoreMenu = false;
    onDuplicate();
  }

  function handleShowInfoClick() {
    showMoreMenu = false;
    onShowInfo();
  }

  function handleShowVersionHistoryClick() {
    showMoreMenu = false;
    onShowVersionHistory();
  }

  function handleDeleteClick() {
    showMoreMenu = false;
    onDelete();
  }

  function handleLockClick() {
    showMoreMenu = false;
    onLock?.();
  }
</script>

<!-- Toolbar -->
<div
  class="border-b border-gray-200 dark:border-gray-700 p-2 flex flex-wrap tablet:flex-nowrap items-center gap-2"
  style:background-color={toolbarBackgroundColor}
>
  <!-- Mobile: Back Button with app name for larger hit area -->
  {#if onBackToList}
    <button
      on:click={onBackToList}
      class="tablet:hidden py-2 pl-2 pr-3 hover:bg-gray-100 dark:hover:bg-gray-800 rounded-md transition-colors flex-shrink-0 flex items-center gap-1 -ml-1"
      title={$_('editor.backToNotes')}
      aria-label={$_('editor.backToNotes')}
    >
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 19l-7-7 7-7" />
      </svg>
      <span class="text-sm font-medium text-gray-700 dark:text-gray-300">{$_('app.name')}</span>
    </button>
  {/if}

  <!-- Pin Button (icon only) -->
  <button
    on:click={onPin}
    disabled={isDraftMode}
    class="p-2 hover:bg-gray-100 dark:hover:bg-gray-800 rounded-md transition-colors flex-shrink-0 disabled:opacity-50 disabled:cursor-not-allowed"
    title={isDraftMode ? $_('editor.tooltips.saveNoteFirst') : (pinned ? $_('editor.tooltips.unpinNote') : $_('editor.tooltips.pinNote'))}
    aria-label={isDraftMode ? $_('editor.tooltips.saveNoteFirst') : (pinned ? $_('editor.tooltips.unpinNote') : $_('editor.tooltips.pinNote'))}
  >
    {#if pinned}
      <svg class="w-5 h-5 text-yellow-500" fill="currentColor" viewBox="0 0 24 24">
        <path d="M12 2l3.09 6.26L22 9.27l-5 4.87 1.18 6.88L12 17.77l-6.18 3.25L7 14.14 2 9.27l6.91-1.01L12 2z" />
      </svg>
    {:else}
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M11.049 2.927c.3-.921 1.603-.921 1.902 0l1.519 4.674a1 1 0 00.95.69h4.915c.969 0 1.371 1.24.588 1.81l-3.976 2.888a1 1 0 00-.363 1.118l1.518 4.674c.3.922-.755 1.688-1.538 1.118l-3.976-2.888a1 1 0 00-1.176 0l-3.976 2.888c-.783.57-1.838-.197-1.538-1.118l1.518-4.674a1 1 0 00-.363-1.118l-3.976-2.888c-.784-.57-.38-1.81.588-1.81h4.914a1 1 0 00.951-.69l1.519-4.674z" />
      </svg>
    {/if}
  </button>

  <!-- Syntax Language Selector -->
  <select
    value={language}
    on:change={onLanguageChange}
    class="px-2 py-1.5 text-sm border border-gray-300 dark:border-gray-600 rounded bg-white dark:bg-gray-800 text-gray-900 dark:text-gray-100 focus:outline-none focus:ring-2 focus:ring-blue-500 flex-shrink-0"
    title={$_('editor.syntaxHighlight')}
  >
    {#each availableLanguages as lang}
      <option value={lang.id}>{lang.name}</option>
    {/each}
  </select>

  <!-- Editor Mode Toggle (only for markdown, not in preview) -->
  {#if language === 'markdown' && !showPreview && onEditorModeChange}
    <div class="flex items-center border border-gray-300 dark:border-gray-600 rounded overflow-hidden flex-shrink-0">
      <button
        on:click={() => onEditorModeChange?.('raw')}
        class="px-2 py-1.5 text-sm transition-colors {editorMode === 'raw' ? 'bg-blue-100 dark:bg-blue-900/50 text-blue-700 dark:text-blue-300' : 'bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700'}"
        title={$_('editor.wysiwyg.rawMode')}
      >
        <span class="hidden tablet:inline">{$_('editor.wysiwyg.rawMode')}</span>
        <span class="tablet:hidden">Aa</span>
      </button>
      <button
        on:click={() => onEditorModeChange?.('wysiwyg')}
        class="px-2 py-1.5 text-sm transition-colors {editorMode === 'wysiwyg' ? 'bg-blue-100 dark:bg-blue-900/50 text-blue-700 dark:text-blue-300' : 'bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700'}"
        title={$_('editor.wysiwyg.visualMode')}
      >
        <span class="hidden tablet:inline">{$_('editor.wysiwyg.visualMode')}</span>
        <span class="tablet:hidden">
          <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M11 5H6a2 2 0 00-2 2v11a2 2 0 002 2h11a2 2 0 002-2v-5m-1.414-9.414a2 2 0 112.828 2.828L11.828 15H9v-2.828l8.586-8.586z" />
          </svg>
        </span>
      </button>
    </div>
  {/if}

  <!-- Preview/Edit Toggle (shown when contextually appropriate) -->
  {#if canPreview}
    <button
      on:click={onTogglePreview}
      class="px-2 py-1.5 text-sm border border-gray-300 dark:border-gray-600 rounded bg-white dark:bg-gray-800 text-gray-900 dark:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-700 focus:outline-none focus:ring-2 focus:ring-blue-500 flex-shrink-0 flex items-center gap-1.5"
      title={showPreview ? $_('editor.edit') : $_('editor.preview')}
      data-testid="btn-preview"
    >
      {#if showPreview}
        <span>📝</span>
        <span class="hidden tablet:inline">{$_('editor.edit')}</span>
      {:else}
        <span>👁️</span>
        <span class="hidden tablet:inline">{$_('editor.preview')}</span>
      {/if}
    </button>
  {/if}

  <!-- Attachments Button (Mobile only) -->
  {#if forceMobileLayout}
    <button
      on:click={onShowAttachments}
      class="px-2 py-1.5 text-sm border border-gray-300 dark:border-gray-600 rounded bg-white dark:bg-gray-800 text-gray-900 dark:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-700 focus:outline-none focus:ring-2 focus:ring-blue-500 flex-shrink-0 flex items-center gap-1.5"
      title={$_('editor.attachments')}
    >
      <span>📎</span>
      <span class="hidden tablet:inline">{$_('editor.attachments')}</span>
      {#if attachmentCount > 0}
        <span class="px-1.5 py-0.5 text-xs bg-blue-100 dark:bg-blue-900 text-blue-700 dark:text-blue-200 rounded">
          {attachmentCount}
        </span>
      {/if}
    </button>
  {/if}

  <!-- Insert Drawing Button -->
  {#if onInsertDrawing && !readOnly}
    <button
      on:click={onInsertDrawing}
      class="p-2 hover:bg-gray-100 dark:hover:bg-gray-800 rounded-md transition-colors flex-shrink-0"
      title={$_('ink.insert')}
      aria-label={$_('ink.insert')}
      data-testid="btn-insert-drawing"
    >
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M4 20h16M4 14c0-5 7-7 7-4 0 2.500-4 3-4 5.500 0 2 3 1.500 5-.5l7.500-7.500a2.121 2.121 0 00-3-3L9 12m6.500-7.500l4 4" />
      </svg>
    </button>
  {/if}

  <div class="flex-1"></div>

  <!-- More Menu. At the end also when the row wraps, as the menu opens to the left. -->
  <div class="more-menu-container relative ml-auto flex-shrink-0" bind:this={menuContainerRef}>
    <button
      on:click={toggleMoreMenu}
      class="p-2 hover:bg-gray-100 dark:hover:bg-gray-800 rounded-md transition-colors"
      title={$_('editor.moreActions')}
      aria-label={$_('editor.moreActions')}
      data-testid="btn-more-actions"
    >
      <svg class="w-5 h-5" fill="currentColor" viewBox="0 0 24 24">
        <path d="M12 8c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm0 2c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm0 6c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z" />
      </svg>
    </button>

    {#if showMoreMenu}
      <div class="absolute right-0 mt-1 w-48 bg-white dark:bg-gray-800 rounded-md shadow-lg border border-gray-200 dark:border-gray-700 z-50 max-h-[calc(100vh-6.75rem)] overflow-y-auto">
        <div class="py-1">
          {#if isText}
            <button
              on:click={handleUndoClick}
              disabled={readOnly}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
            >
              <span>↶</span>
              <span>{$_('editor.undo')}</span>
            </button>

            <button
              on:click={handleRedoClick}
              disabled={readOnly}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
            >
              <span>↷</span>
              <span>{$_('editor.redo')}</span>
            </button>

            <div class="border-t border-gray-200 dark:border-gray-700 my-1"></div>

            <button
              on:click={handleWordWrapClick}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            >
              {#if wordWrap}
                <span>↩️</span>
                <span>{$_('editor.wordWrapOn')}</span>
              {:else}
                <span>➡️</span>
                <span>{$_('editor.wordWrapOff')}</span>
              {/if}
            </button>
          {/if}

          <button
            on:click={handleSetColorClick}
            class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
          >
            {#if colorPreviewHex}
              <span class="w-4 h-4 rounded border border-gray-300 dark:border-gray-600 flex-shrink-0" style="background-color: {colorPreviewHex}"></span>
            {:else}
              <span>🎨</span>
            {/if}
            <span>{$_('editor.setColor')}</span>
          </button>

          <button
            on:click={handleArchiveClick}
            disabled={isDraftMode}
            class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <span>📦</span>
            <span>{archived ? $_('archive.unarchive') : $_('archive.archive')}</span>
          </button>

          {#if onLock}
            <button
              on:click={handleLockClick}
              disabled={isDraftMode || archived}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
              title={locked ? $_('editor.lock.unlockTooltip') : $_('editor.lock.lockTooltip')}
            >
              {#if locked}
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M8 11V7a4 4 0 118 0m-4 8v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2z" />
                </svg>
              {:else}
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z" />
                </svg>
              {/if}
              <span>{locked ? $_('editor.lock.unlock') : $_('editor.lock.lock')}</span>
            </button>
          {/if}

          <div class="border-t border-gray-200 dark:border-gray-700 my-1"></div>

          {#if isText}
            <button
              on:click={handleCopyClick}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            >
              <span>📋</span>
              <span class="flex-1">{$_('editor.copyContent')}</span>
              {#if copyNoteShortcut}
                <span class="text-xs text-gray-500 dark:text-gray-400">{copyNoteShortcut}</span>
              {/if}
            </button>
          {/if}

          {#if onCopyLink}
            <button
              on:click={handleCopyLinkClick}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            >
              <span>🔗</span>
              <span class="flex-1">{$_('editor.copyLink')}</span>
            </button>
          {/if}

          {#if isText}
            <button
              on:click={handleExportClick}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            >
              <span>💾</span>
              <span class="flex-1">{$_('editor.exportToFile')}</span>
            </button>

            <button
              on:click={handlePrintPdfClick}
              class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            >
              <span>🖨️</span>
              <span class="flex-1">{$_('editor.printPdf')}</span>
            </button>
          {/if}

          <button
            on:click={handleDuplicateClick}
            class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
          >
            <span>📄</span>
            <span class="flex-1">{$_('editor.duplicateNote')}</span>
          </button>

          <button
            on:click={handleShowInfoClick}
            class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
          >
            <span>ℹ️</span>
            <span class="flex-1">{$_('editor.info')}</span>
            {#if noteInfoShortcut}
              <span class="text-xs text-gray-500 dark:text-gray-400">{noteInfoShortcut}</span>
            {/if}
          </button>

          <button
            on:click={handleShowVersionHistoryClick}
            class="w-full px-4 py-2 text-left text-sm hover:bg-gray-100 dark:hover:bg-gray-700 flex items-center gap-2"
            data-testid="btn-version-history"
          >
            <span>📜</span>
            <span class="flex-1">{$_('editor.versionHistory')}</span>
            {#if versionHistoryShortcut}
              <span class="text-xs text-gray-500 dark:text-gray-400">{versionHistoryShortcut}</span>
            {/if}
          </button>

          <div class="border-t border-gray-200 dark:border-gray-700 my-1"></div>

          <button
            on:click={handleDeleteClick}
            disabled={locked}
            class="w-full px-4 py-2 text-left text-sm hover:bg-red-50 dark:hover:bg-red-900/20 text-red-600 dark:text-red-400 flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed disabled:hover:bg-transparent"
            title={locked ? $_('editor.lock.mustUnlockToDelete') : undefined}
          >
            <span>🗑️</span>
            <span>{$_('editor.deleteNote')}</span>
          </button>
        </div>
      </div>
    {/if}
  </div>

  <!-- Close Button (icon only) -->
  <button
    on:click={onClose}
    class="p-2 hover:bg-gray-100 dark:hover:bg-gray-800 rounded-md transition-colors flex-shrink-0"
    title={$_('editor.closeNote')}
    aria-label={$_('editor.closeNote')}
  >
    <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
    </svg>
  </button>
</div>
