<script lang="ts">
  import { onMount, onDestroy, tick } from 'svelte';
  import { isLocked, isLocking, coveredBy, notes, settings, searchQuery, filteredNotes, selectNote, isContentOnlyUpdate, archiveMode, toggleArchiveMode, isSyncing } from './lib/stores/appStore';
  import { addNoteToStoreAndSearch, clearDecryptedState } from './lib/stores/storeHelpers';
  import { pendingSyncSetup } from './lib/services/cspService';
  import { initDB, noteService, settingsRepository, isLocked as checkLocked, searchService, initI18n, getInitialLocale, AVAILABLE_LOCALES, syncService, syncRepository, appUpdateService, versionRepository } from './lib/services';
  import { startAutoLock, stopAutoLock } from './lib/services/autoLockService';
  import { listenForLockElsewhere } from './lib/services/lockService';
  import { keyManager } from './lib/services/keyManager';
  import { loadSealedProblems, resetVaultHealth, undecryptableNotes } from './lib/services/vaultHealthService';
  import { followUp, forgetMove, seeToAccount } from './lib/services/accountMove';
  import { followSync, forgetScreens, isHealthAskedFor, openElsewhere } from './lib/services/accountScreens';
  import { forgetAccount } from './lib/services/syncAccount';
  import { forgetUnlock, onUnlocked } from './lib/services/unlockFollowUp';
  import { toast } from './lib/utils/toast.svelte';
  import { get } from 'svelte/store';
  import { sessionStorageService } from './lib/services/sessionStorageService';
  import { locale, _, waitLocale } from 'svelte-i18n';
  import type { DecryptedNote } from './lib/types';
  import { DEFAULT_SETTINGS } from './lib/types';
  import { getCurrentNotebook } from './lib/utils/notebookPath';
  import { DRAWING_LANGUAGE } from './lib/utils/drawingNote';
  import { blankToReuse } from './lib/utils/newNote';
  import { saveOpenNote } from './lib/utils/saveOpenNote';
  import UnlockScreen from './lib/components/UnlockScreen.svelte';
  import Header from './lib/components/Header.svelte';
  import NoteList from './lib/components/NoteList.svelte';
  import EditorPane from './lib/components/EditorPane.svelte';
  import SettingsModal from './lib/components/SettingsModal.svelte';
  import KeyboardShortcuts from './lib/components/KeyboardShortcuts.svelte';
  import RecycleBin from './lib/components/RecycleBin.svelte';
  import InboxPanel from './lib/components/InboxPanel.svelte';
  import KeyboardShortcutsHelp from './lib/components/KeyboardShortcutsHelp.svelte';
  import UpdateBanner from './lib/components/UpdateBanner.svelte';
  import Toast from './lib/components/Toast.svelte';
  import BulkOperationsToolbar from './lib/components/BulkOperationsToolbar.svelte';
  import AccountDialogs from './lib/components/account/AccountDialogs.svelte';
  import AccountNotice from './lib/components/account/AccountNotice.svelte';
  import BackupReminderBanner from './lib/components/BackupReminderBanner.svelte';
  import CommandPalette from './lib/components/CommandPalette.svelte';
  import ResizableSplitter from './lib/components/ResizableSplitter.svelte';
  import SwipeHintOverlay from './lib/components/SwipeHintOverlay.svelte';

  let initialized = false;
  let loadingNotes = false;
  let loadingProgress = { current: 0, total: 0 };
  let loadGeneration = 0; // Invalidates background batches from a superseded loadNotes run
  // console.log that the production build keeps (see vite.config.ts)
  const keepInProduction = console.log.bind(console);
  let keyManagerLockUnsubscribe: (() => void) | null = null;
  let lockElsewhereUnsubscribe: (() => void) | null = null;
  let followSyncUnsubscribe: (() => void) | null = null;
  let showSettings = false;
  let settingsInitialTab: 'general' | 'sync' | 'advanced' | null = null;
  let showRecycleBin = false;
  let showInboxPanel = false;
  let showShortcutsHelp = false;
  let showCommandPalette = false;
  let mobileView: 'list' | 'editor' = 'list'; // Mobile navigation state
  let wasUnlocked = false; // Track if we were previously unlocked (to detect lock transitions)
  let lastSettingsLanguage: string | null = null; // Track language changes to avoid overriding LanguagePicker

  // Determine which layout to use based on layoutMode setting
  // For auto mode: only use mobile layout for narrow screens (phones)
  // Tablets and other wide touch devices get the regular desktop layout
  $: useMobileLayout = $settings.layoutMode === 'mobile' ||
    ($settings.layoutMode === 'auto' && window.matchMedia('(max-width: 767px)').matches);

  let creatingNote = false;

  // Sidebar width constants
  const SIDEBAR_MIN_WIDTH = 200;
  const SIDEBAR_MAX_WIDTH = 500;
  const SIDEBAR_DEFAULT_WIDTH = 320;

  // Reactive sidebar width derived from settings
  $: sidebarWidth = $settings.sidebarWidth ?? SIDEBAR_DEFAULT_WIDTH;

  /**
   * Update sidebar width in local state during drag (no persistence yet)
   */
  function handleSidebarWidthChange(newWidth: number) {
    settings.update(s => ({ ...s, sidebarWidth: newWidth }));
  }

  /**
   * Persist sidebar width to IndexedDB on drag end
   */
  async function handleSidebarWidthCommit(newWidth: number) {
    try {
      const updated = await settingsRepository.update({ sidebarWidth: newWidth });
      settings.set({ ...DEFAULT_SETTINGS, ...updated });
    } catch (error) {
      console.warn('Failed to persist sidebar width:', error);
    }
  }

  const handleNewNote = () => openNew('note');
  const handleNewDrawing = () => openNew('drawing');

  async function openNew(kind: 'note' | 'drawing') {
    if (creatingNote) return; // Prevent multiple clicks

    creatingNote = true;
    try {
      // What the open note holds has to be stored before it is judged blank
      if (!(await saveOpenNote())) return;
      const existingBlank = await blankToReuse($notes, kind);

      if (existingBlank) {
        // Nothing to write: show it as if it were new
        const now = new Date().toISOString();
        const updatedNote: DecryptedNote = {
          ...existingBlank,
          createdAt: now,
          modifiedAt: now,
        };

        // Update in store and reorder
        notes.update(allNotes => {
          // Remove the blank note from its current position
          const filtered = allNotes.filter(n => n.id !== existingBlank.id);
          // Insert at the top (after pinned notes)
          const pinnedCount = filtered.filter(n => n.pinned).length;
          const reordered = [...filtered];
          reordered.splice(pinnedCount, 0, updatedNote);
          return reordered;
        });

        searchService.updateNote(updatedNote);
        selectNote(existingBlank.id);
      } else {
        // Create new note
        const newNote = await noteService.createNote('', [], kind === 'drawing' ? { syntaxLanguage: DRAWING_LANGUAGE } : undefined);

        // Decrypt the note before adding to store
        const decryptedNote = await noteService.getNote(newNote.id);
        if (!decryptedNote) {
          throw new Error('Failed to retrieve newly created note');
        }

        // Add decrypted note to store and search index
        addNoteToStoreAndSearch(decryptedNote);
        selectNote(decryptedNote.id);

        // Trigger background sync for new note
        syncService.triggerBackgroundSync();
      }

      // Switch to editor view on mobile
      mobileView = 'editor';
    } catch (error) {
      console.error('Failed to create note:', error);
    } finally {
      creatingNote = false;
    }
  }

  function handleOpenSettings() {
    showSettings = true;
  }

  function handleOpenVaultHealth() {
    isHealthAskedFor.set(true);
    openSettingsAt('advanced');
  }

  /** Also if they are open at another tab, which was opened by hand */
  async function openSettingsAt(tab: NonNullable<typeof settingsInitialTab>) {
    settingsInitialTab = null;
    await tick();
    settingsInitialTab = tab;
    showSettings = true;
  }

  // What a card about the account sends to
  $: if ($openElsewhere) {
    if ($openElsewhere === 'health') {
      handleOpenVaultHealth();
    } else {
      openSettingsAt('sync');
    }
    openElsewhere.set(null);
  }

  function handleOpenNoteFromSettings(noteId: string) {
    showSettings = false;
    selectNote(noteId);
    mobileView = 'editor';
  }

  function handleOpenRecycleBin() {
    showRecycleBin = true;
  }

  function handleOpenInbox() {
    showInboxPanel = true;
  }

  function handleOpenShortcutsHelp() {
    showShortcutsHelp = true;
  }

  function handleOpenSearchHelp() {
    window.dispatchEvent(new CustomEvent('open-search-help'));
  }

  function handleOpenCommandPalette() {
    showCommandPalette = true;
  }

  function handleCommandPaletteAction(actionId: string) {
    showCommandPalette = false;
    switch (actionId) {
      case 'focusSearch': handleFocusSearch(); break;
      case 'newNote': handleNewNote(); break;
      case 'newDrawing': handleNewDrawing(); break;
      case 'openSettings': handleOpenSettings(); break;
      case 'openRecycleBin': handleOpenRecycleBin(); break;
      case 'openArchive': toggleArchiveMode(); break;
      case 'lockApp':
        // Dispatch lock via the same mechanism KeyboardShortcuts uses
        window.dispatchEvent(new CustomEvent('command-palette-action', { detail: actionId }));
        break;
      case 'showShortcuts': handleOpenShortcutsHelp(); break;
      default:
        // Dispatch as custom event for EditorPane to handle
        window.dispatchEvent(new CustomEvent('command-palette-action', { detail: actionId }));
        break;
    }
  }

  function handleFocusSearch() {
    // Try desktop search first, fallback to mobile
    const desktopInput = document.getElementById('search-input') as HTMLInputElement;
    const mobileInput = document.getElementById('search-input-mobile') as HTMLInputElement;

    if (desktopInput && window.getComputedStyle(desktopInput).display !== 'none') {
      desktopInput.focus();
    } else if (mobileInput) {
      mobileInput.focus();
    }
  }

  // Reference to EditorPane for calling close() method
  let editorPaneRef: { close: () => void } | undefined;
  let showBackSpinner = false;
  let backSpinnerTimeout: number | null = null;

  function handleBackToList() {
    // Show spinner immediately
    showBackSpinner = true;

    // Minimum 200ms delay before hiding editor
    backSpinnerTimeout = window.setTimeout(() => {
      mobileView = 'list';
      showBackSpinner = false;
      backSpinnerTimeout = null;
    }, 200);
  }

  // Handler for Header back button - triggers EditorPane close with version creation
  function handleHeaderBackToList() {
    if (editorPaneRef) {
      editorPaneRef.close();
    } else {
      // Fallback if ref not available
      handleBackToList();
    }
  }

  function handleNoteSelect() {
    // Switch to editor view on mobile when a note is selected
    mobileView = 'editor';
  }

  function applyTheme(theme: 'light' | 'dark' | 'auto') {
    if (theme === 'dark') {
      document.documentElement.classList.add('dark');
    } else if (theme === 'light') {
      document.documentElement.classList.remove('dark');
    } else {
      // Auto mode - use system preference
      if (window.matchMedia('(prefers-color-scheme: dark)').matches) {
        document.documentElement.classList.add('dark');
      } else {
        document.documentElement.classList.remove('dark');
      }
    }
  }

  onMount(async () => {
    try {
      // Update document title based on notebook
      const notebook = getCurrentNotebook();
      if (notebook.id === 'main') {
        document.title = 'Jottery';
      } else {
        document.title = `Jottery: ${notebook.displayName}`;
      }

      // Initialize database
      await initDB();

      // Load settings (merge with defaults to ensure new fields exist)
      let userSettings = DEFAULT_SETTINGS;
      try {
        userSettings = await settingsRepository.get();
      } catch (error) {
        // If settings read fails (e.g., QuotaExceededError), use defaults
        console.warn('Failed to load settings, using defaults:', error);
      }
      settings.set({ ...DEFAULT_SETTINGS, ...userSettings });

      // Only for tooling against the dev server. In a release this would hand the
      // decrypted vault to any script that ran in the page.
      if (import.meta.env.DEV) {
        (window as any).__appContext = {
          settingsRepository,
          settings,
          DEFAULT_SETTINGS,
          noteService,
          versionRepository,
          syncService,
          isSyncing,
        };
      }

      // Initialize i18n with user's language preference
      const initialLocale = getInitialLocale(userSettings.language);
      initI18n(initialLocale);
      locale.set(initialLocale);

      // Don't save auto-detected language to IndexedDB during onMount.
      // This allows the user to change language on the landing page before setup,
      // and the choice will be persisted by refreshSettings() after unlock.

      // Check for theme override from URL parameter (?theme=light or ?theme=dark)
      const urlParams = new URLSearchParams(window.location.search);
      const themeParam = urlParams.get('theme');
      const themeToApply = (themeParam === 'light' || themeParam === 'dark') ? themeParam : userSettings.theme;

      // Apply theme
      applyTheme(themeToApply);

      // Check lock status
      isLocked.set(checkLocked());

      // Surface every master-key clear in the UI. keyManager.clearMasterKey()
      // can fire from its own setTimeout, from an ApplicationLockedError catch,
      // or from autoLockService — without this hook the UI silently stays on
      // the editor while saves have already started throwing.
      keyManagerLockUnsubscribe = keyManager.onLock(() => {
        sessionStorageService.clear();
        isLocked.set(true);
      });
      lockElsewhereUnsubscribe = listenForLockElsewhere();
      onUnlocked(followUp);
      followSyncUnsubscribe = followSync();

      // Start version checking (only in production)
      appUpdateService.startChecking();

      initialized = true;
    } catch (error) {
      console.error('Failed to initialize app:', error);
      // Even on error, mark as initialized so the UI renders
      // This allows users to access settings/delete database when quota is exceeded
      if (error instanceof Error && error.name === 'QuotaExceededError') {
        console.warn('Storage quota exceeded. You may need to delete data or clear storage.');
        settings.set(DEFAULT_SETTINGS);
        initI18n(getInitialLocale(''));
        isLocked.set(true);
        initialized = true;
      }
    }
  });

  onDestroy(() => {
    if (backSpinnerTimeout !== null) {
      clearTimeout(backSpinnerTimeout);
    }
    lockElsewhereUnsubscribe?.();
    followSyncUnsubscribe?.();
    onUnlocked(undefined);
    if (keyManagerLockUnsubscribe) {
      keyManagerLockUnsubscribe();
      keyManagerLockUnsubscribe = null;
    }
  });

  // Watch for theme changes (but respect URL parameter and localStorage overrides)
  $: if ($settings && initialized) {
    const urlParams = new URLSearchParams(window.location.search);
    const themeParam = urlParams.get('theme');
    let themeToApply: 'light' | 'dark' | 'auto' = $settings.theme;
    if (themeParam === 'light' || themeParam === 'dark') {
      themeToApply = themeParam;
    } else {
      // Check for theme set on unlock screen (stored in localStorage before settings are available)
      try {
        const landingTheme = localStorage.getItem('jottery-theme');
        if (landingTheme === 'light' || landingTheme === 'dark') {
          themeToApply = landingTheme;
        }
      } catch {}
    }
    applyTheme(themeToApply);
  }

  // Watch for language changes in settings (e.g., from Settings Modal or refreshSettings)
  // Only set locale when the language field ACTUALLY changes — not on every $settings mutation.
  // This prevents overriding the LanguagePicker's explicit locale.set() when unrelated
  // settings (theme, sidebar width, etc.) change.
  $: if ($settings && initialized) {
    if ($settings.language !== lastSettingsLanguage) {
      lastSettingsLanguage = $settings.language;
      const newLocale = getInitialLocale($settings.language);
      locale.set(newLocale);
    }
  }

  // Watch lock status and load notes when unlocked
  $: if (!$isLocked && initialized) {
    wasUnlocked = true;
    // Reload settings from IndexedDB (may have been updated during unlock, e.g., credential import)
    refreshSettings();
    loadNotes();
    // Start auto-sync if enabled
    startAutoSync();
    // The page reloaded so that a new sync server could be reached: go on with the setup
    if (pendingSyncSetup()) {
      settingsInitialTab = 'sync';
      showSettings = true;
    }
  }

  // Stop auto-lock and auto-sync when locked
  $: if ($isLocked && initialized) {
    stopAutoLock();
    syncService.disableAutoSync();
    syncService.disconnectFromSyncEvents();
    resetVaultHealth();
    forgetUnlock();
    forgetMove();
    forgetAccount();
    forgetScreens();
    if (wasUnlocked) {
      wasUnlocked = false;
    }
  }

  // Auto-lock follows the lock state and the current timeout, and Remember Password
  // switches it off. This depends on the value alone, so unrelated settings changes
  // don't restart the timer. Zero turns it off.
  $: autoLockMinutes = $settings.rememberPassword ? 0 : $settings.autoLockTimeout;
  $: if (!$isLocked && initialized) {
    if (autoLockMinutes > 0) {
      startAutoLock(autoLockMinutes);
    } else {
      stopAutoLock();
    }
  }

  /**
   * Refresh settings from IndexedDB
   * Called after unlock to pick up any changes made during credential import.
   * Also picks up language changes made on the landing page before unlock.
   */
  async function refreshSettings() {
    try {
      const userSettings = await settingsRepository.get();

      // Check if user selected a language on the landing page (stored in localStorage
      // by LanguagePicker but not yet persisted to IndexedDB settings)
      try {
        const landingLocale = localStorage.getItem('jottery-locale');
        if (landingLocale && AVAILABLE_LOCALES.some(l => l.code === landingLocale)) {
          userSettings.language = landingLocale;
          await settingsRepository.update({ language: landingLocale });
          localStorage.removeItem('jottery-locale');
        }
      } catch {
        // Ignore localStorage errors (privacy mode, file:// URLs, etc.)
      }

      // Check if user toggled theme on the unlock screen (stored in localStorage)
      try {
        const landingTheme = localStorage.getItem('jottery-theme');
        if (landingTheme === 'light' || landingTheme === 'dark') {
          userSettings.theme = landingTheme as 'light' | 'dark';
          await settingsRepository.update({ theme: landingTheme });
          localStorage.removeItem('jottery-theme');
        }
      } catch {
        // Ignore localStorage errors
      }

      settings.set({ ...DEFAULT_SETTINGS, ...userSettings });
    } catch (error) {
      console.error('Failed to refresh settings:', error);
    }
  }

  async function loadNotes() {
    if (loadingNotes) return; // Prevent concurrent calls (multiple reactives can trigger this)
    const generation = ++loadGeneration;
    const startTime = performance.now();
    // Phase timings stay in production builds on purpose: they are how a slow
    // "loading notes" on a real vault gets diagnosed, and hold only phase names
    // and counts. (The build drops plain console.log calls; a bound copy survives.)
    const logPhase = (name: string, detail = '') =>
      keepInProduction(`[App] loadNotes: ${name} at ${Math.round(performance.now() - startTime)}ms${detail}`);
    try {
      loadingNotes = true;
      resetVaultHealth();
      // What the last sync left unsettled, which a note's own notice needs too
      loadSealedProblems().catch(error => console.warn('Could not read what isn\'t in step:', error));

      const loadedNoteIds = new Set<string>();

      // Get total count for progress reporting
      const totalCount = await noteService.getStats().then(s => s.active);
      loadingProgress = { current: 0, total: totalCount };
      logPhase('counted active notes', ` (${totalCount})`);

      // Reliable completion signal from the service — never inferred from note
      // counts, because undecryptable notes are skipped and counts would never match.
      // When every note fits in the first batch the service fires this synchronously,
      // before getAllNotesBatched() has even returned, so record completion in a flag
      // that the first-batch code below checks before touching loadingProgress
      let backgroundLoadDone = false;
      const finishLoading = () => {
        if (generation !== loadGeneration || $isLocked) return;
        backgroundLoadDone = true;
        logPhase('background decryption complete', ` (${loadedNoteIds.size}/${totalCount} notes loaded)`);
        loadingProgress = { current: 0, total: 0 };

        const failedCount = get(undecryptableNotes).length;
        if (failedCount > 0) {
          toast.info(
            $_('vaultHealth.loadToast', { values: { count: failedCount } }),
            { label: $_('vaultHealth.loadToastAction'), onClick: handleOpenVaultHealth }
          );
        }

        // Create welcome note for new vaults (skip in test and demo environments).
        // Check both loaded count AND repository count to avoid injecting the welcome
        // note when notes exist but decryption partially failed
        const skipWelcome = window.location.pathname.startsWith('/test') || new URLSearchParams(window.location.search).has('nowelcome');
        if (loadedNoteIds.size === 0 && totalCount === 0 && !$settings.welcomeNoteCreated && !$settings.syncEnabled && !skipWelcome) {
          createWelcomeNote().catch(error => console.error('Failed to create welcome note:', error));
        }
      };

      // Load first batch, then stream the remaining batches straight into the UI
      const firstBatch = await noteService.getAllNotesBatched(
        $settings.sortOrder,
        200, // First 200 notes render immediately
        (moreBatch) => {
          if (generation !== loadGeneration || $isLocked) return; // Stale run or app locked
          const newNotes = moreBatch.filter(note => {
            if (loadedNoteIds.has(note.id)) {
              return false;
            }
            loadedNoteIds.add(note.id);
            return true;
          });
          if (newNotes.length === 0) return;

          // Index incrementally before appending so the reactive search sees the
          // new notes. Must NOT use indexNotes() here: it reconciles against the
          // full array and would remove previously indexed batches
          newNotes.forEach(note => searchService.updateNote(note));
          // One that was added or read again meanwhile is there already, as it is now
          notes.update(current => {
            const shown = new Set(current.map(({ id }) => id));
            return [...current, ...newNotes.filter(({ id }) => !shown.has(id))];
          });
          loadingProgress = { current: loadedNoteIds.size, total: totalCount };
        },
        finishLoading
      );

      firstBatch.forEach(note => loadedNoteIds.add(note.id));
      if (!backgroundLoadDone) {
        loadingProgress = { current: loadedNoteIds.size, total: totalCount };
      }
      searchService.indexNotes(firstBatch);
      logPhase('first batch decrypted and indexed', ` (${firstBatch.length} notes)`);

      // Render the first batch immediately; clearing loadingNotes first lets the
      // reactive search block populate filteredNotes as notes arrive
      loadingNotes = false;
      notes.set(firstBatch);
      await performSearch();
      logPhase('first batch rendered');
    } catch (error) {
      console.error('Failed to load notes:', error);
      loadingNotes = false;
      loadingProgress = { current: 0, total: 0 };
    }
  }

  async function createWelcomeNote() {
    try {
      // Ensure locale is fully loaded before creating the welcome note
      // (locale files are lazy-loaded via dynamic import)
      await waitLocale();
      const content = $_('welcomeNote.content');
      const tagString = $_('welcomeNote.tags');
      const tags = tagString.split(',').map(t => t.trim()).filter(t => t.length > 0);

      const newNote = await noteService.createNote(content, tags, {
        syntaxLanguage: 'markdown',
        pinned: true,
      });

      const decryptedNote = await noteService.getNote(newNote.id);
      if (decryptedNote) {
        addNoteToStoreAndSearch(decryptedNote);
        searchService.indexNotes([decryptedNote]);
        await performSearch();
      }

      // Mark as created so it's not recreated
      settings.update(s => ({ ...s, welcomeNoteCreated: true }));
      await settingsRepository.update({ welcomeNoteCreated: true });
    } catch (error) {
      console.error('Failed to create welcome note:', error);
    }
  }

  async function startAutoSync() {
    try {
      // Check user settings first - this is the primary source of truth
      if (!$settings.syncEnabled) {
        return;
      }

      const syncMetadata = await syncRepository.getMetadata();
      if (syncMetadata?.syncEnabled) {
        const interval = syncMetadata.autoSyncInterval || 5;
        syncService.enableAutoSync(interval);

        // Connect to SSE for real-time sync notifications
        // This runs in background - errors are handled internally
        syncService.connectToSyncEvents();

        // Trigger sync on unlock to get latest changes
        await seeToAccount();
        if (!$isLocked) syncService.syncNow();
      }
    } catch (error) {
      console.error('Failed to start auto-sync:', error);
    }
  }

  async function performSearch() {
    const results = await searchService.searchNotes($searchQuery, $notes, $settings.sortOrder, $archiveMode);
    filteredNotes.set(results);
  }

  // Clear notes when locked (loading is handled by the unlock reactive at line 349)
  $: if ($isLocked) {
    clearDecryptedState();
  }

  // Perform search when query changes (indexing happens in loadNotes)
  $: {
    if ($notes.length > 0 && !loadingNotes) {
      // Skip full search for mobile back navigation only
      // This flag is only set when closing a note on mobile (via back button)
      // Desktop always runs full search to maintain proper sort order
      if ($isContentOnlyUpdate) {
        isContentOnlyUpdate.set(false);
        // Update the note in filteredNotes to reflect the content change
        // without running a full search (which is expensive with many notes)
        // Use a Map for O(1) lookups instead of O(n) find() calls
        const notesMap = new Map($notes.map(n => [n.id, n]));
        filteredNotes.update(current => {
          return current.map(note => notesMap.get(note.id) || note);
        });
      } else {
        // Only search, don't re-index (indexing happens once in loadNotes)
        performSearch();
      }
    } else {
      filteredNotes.set([]);
    }
    // Make reactive to searchQuery and archiveMode
    $searchQuery;
    $archiveMode;
  }
</script>

{#if !initialized}
  <div class="h-screen w-screen flex items-center justify-center bg-gray-50 dark:bg-gray-900">
    <div class="text-center">
      <div class="animate-spin rounded-full h-12 w-12 border-b-2 border-blue-600 mx-auto mb-4"></div>
      <p class="text-gray-600 dark:text-gray-400">Loading...</p>
    </div>
  </div>
{:else if $isLocked}
  <UnlockScreen />
{:else}
  <!-- Update banner (appears at top when new version available) -->
  <UpdateBanner />

  <!-- Backup reminder banner (appears when backup is due) -->
  <BackupReminderBanner />

  <!-- Skip link for keyboard accessibility -->
  <a
    href="#main-content"
    inert={$coveredBy !== null}
    class="sr-only focus:not-sr-only focus:absolute focus:top-2 focus:left-2 focus:z-50 focus:px-4 focus:py-2 focus:bg-blue-600 focus:text-white focus:rounded-md focus:shadow-lg focus:outline-none"
  >
    {$_('a11y.skipToContent')}
  </a>

  <div class="h-screen w-screen bg-gray-50 dark:bg-gray-900 text-gray-900 dark:text-gray-100 overflow-hidden">
    <div class="flex h-full flex-col">
      <!-- Out of reach under a drawing that fills the window -->
      <div class="contents" inert={$coveredBy !== null}>
      <AccountNotice />
      <Header
        onOpenSettings={handleOpenSettings}
        onNewNote={handleNewNote}
        onNewDrawing={handleNewDrawing}
        onOpenRecycleBin={handleOpenRecycleBin}
        onBackToList={useMobileLayout && mobileView === 'editor' ? handleHeaderBackToList : undefined}
        forceMobileLayout={useMobileLayout}
        disableNewNote={creatingNote}
        {loadingNotes}
        {loadingProgress}
      />
      </div>

      <main id="main-content" class="flex-1 min-h-0 overflow-hidden flex" tabindex="-1" inert={$isLocking}>
        {#if useMobileLayout}
          <!-- Mobile: Keep both components mounted, toggle visibility with CSS -->
          <!-- This preserves NoteList state (scroll position, height cache) across navigation -->
          <div class="w-full h-full relative">
            <div class="absolute inset-0" class:hidden={mobileView !== 'list'}>
              <NoteList onNoteSelect={handleNoteSelect} onOpenInbox={handleOpenInbox} onNewNote={handleNewNote} onOpenSettings={handleOpenSettings} onOpenSearchHelp={handleOpenSearchHelp} {loadingNotes} {loadingProgress} forceMobileLayout={true} />
            </div>
            <div class="absolute inset-0" class:hidden={mobileView !== 'editor'}>
              <EditorPane bind:this={editorPaneRef} onBackToList={handleBackToList} forceMobileLayout={true} />
            </div>
            <!-- Loading spinner overlay -->
            {#if showBackSpinner}
              <div class="absolute inset-0 bg-gray-900/20 dark:bg-black/40 flex items-center justify-center z-50">
                <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl p-4">
                  <svg class="w-8 h-8 animate-spin text-blue-600 dark:text-blue-400" fill="none" viewBox="0 0 24 24">
                    <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
                    <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
                  </svg>
                </div>
              </div>
            {/if}

            <!-- Swipe gesture hints (shown once on first mobile load) -->
            <SwipeHintOverlay show={mobileView === 'list' && !loadingNotes} />
          </div>
        {:else}
          <!-- Desktop: Side-by-side layout with resizable sidebar -->
          <div class="flex w-full h-full min-h-0">
            <!-- Note List Sidebar -->
            <div
              class="h-full min-h-0 border-r border-gray-200 dark:border-gray-700 overflow-hidden flex-shrink-0"
              style="width: {sidebarWidth}px"
              inert={$coveredBy !== null}
            >
              <NoteList onOpenInbox={handleOpenInbox} onNewNote={handleNewNote} onOpenSettings={handleOpenSettings} onOpenSearchHelp={handleOpenSearchHelp} {loadingNotes} {loadingProgress} />
            </div>

            <!-- Resizable splitter between sidebar and editor -->
            <ResizableSplitter
              width={sidebarWidth}
              minWidth={SIDEBAR_MIN_WIDTH}
              maxWidth={SIDEBAR_MAX_WIDTH}
              onWidthChange={handleSidebarWidthChange}
              onWidthCommit={handleSidebarWidthCommit}
            />

            <!-- Editor -->
            <div class="flex-1 h-full min-h-0 overflow-hidden">
              <EditorPane />
            </div>
          </div>
        {/if}
      </main>
    </div>

    <!-- Settings Modal -->
    <SettingsModal
      show={showSettings}
      initialTab={settingsInitialTab}
      onClose={() => { showSettings = false; settingsInitialTab = null; }}
      onOpenNote={handleOpenNoteFromSettings}
      onOpenShortcutsHelp={handleOpenShortcutsHelp}
    />

    <!-- Recycle Bin Modal -->
    <RecycleBin
      show={showRecycleBin}
      onClose={() => showRecycleBin = false}
    />

    <!-- Inbox Panel Modal -->
    <InboxPanel
      show={showInboxPanel}
      onClose={() => showInboxPanel = false}
    />

    <!-- Keyboard Shortcuts Help Modal -->
    <KeyboardShortcutsHelp
      show={showShortcutsHelp}
      onClose={() => showShortcutsHelp = false}
    />

    <!-- Keyboard Shortcuts Handler -->
    <KeyboardShortcuts
      onNewNote={handleNewNote}
      onOpenSettings={handleOpenSettings}
      onFocusSearch={handleFocusSearch}
      onOpenShortcutsHelp={handleOpenShortcutsHelp}
      onOpenRecycleBin={handleOpenRecycleBin}
      onOpenCommandPalette={handleOpenCommandPalette}
    />

    <!-- Command Palette -->
    <CommandPalette
      show={showCommandPalette}
      onClose={() => showCommandPalette = false}
      onAction={handleCommandPaletteAction}
    />

    <!-- Bulk Operations Toolbar -->
    <BulkOperationsToolbar />

    <!-- About the synced account. After the settings, which open them too -->
    <AccountDialogs />

    <!-- Toast Notifications -->
    <Toast />
  </div>
{/if}

<!-- Locking Interstitial -->
{#if $isLocking}
  <div class="fixed inset-0 bg-gray-900 flex items-center justify-center z-[100]" role="status" aria-live="polite">
    <div class="text-center">
      <div class="animate-spin rounded-full h-12 w-12 border-b-2 border-blue-600 mx-auto mb-4"></div>
      <p class="text-white text-lg font-medium">{$_('lock.locking')}</p>
      <p class="text-gray-300 text-sm mt-2">{$_('lock.savingAndSyncing')}</p>
    </div>
  </div>
{/if}
