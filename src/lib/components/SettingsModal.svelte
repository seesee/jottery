<script lang="ts">
  import { onMount, onDestroy, tick } from 'svelte';
  import { settings, isLocked, notes, syncStopped } from '../stores/appStore';
  import { reloadNotes } from '../stores/storeHelpers';
  import { settingsRepository, deleteAllLocalData, noteService, syncService, syncRepository, keyManager, cryptoService, lock, passwordStorageService, sessionStorageService, onboardFromServer, uploadWrappedKeyToServer, verifyUnlockPassword } from '../services';
  import { exportAllNotes, downloadExport, parseImportFile, importNotes, type ImportStrategy } from '../services/exportService';
  import { createBackupFile, downloadBackupFile } from '../services/backupService';
  import { backupSchedulerService } from '../services/backupSchedulerService';
  import { authService } from '../services/authService';
  import { _ } from 'svelte-i18n';
  import { modal, createBackdropHandler } from '../actions';
  import type { Theme, SyncStatus, KeyboardShortcut, KeyboardShortcuts, QuickCommandConfig } from '../types';
  import { DEFAULT_KEYBOARD_SHORTCUTS, DEFAULT_QUICK_COMMANDS } from '../types';
  import ConfirmModal from './ConfirmModal.svelte';
  import DocumentationModal from './DocumentationModal.svelte';
  import ProgressModal from './ProgressModal.svelte';
  import PasswordInput from './PasswordInput.svelte';
  import TabContainer from './TabContainer.svelte';
  import { GeneralTab, EditorTab, KeyboardTab, SyncTab, AdvancedTab, AboutTab, ColorsTab } from './settings';
  import { toast } from '../utils/toast.svelte';
  import { isSamePassword } from '../utils/passwordRules';
  import { shortcutProblem, type ShortcutProblem } from '../utils/shortcutRecording';
  import { onboardingErrorKey } from '../utils/onboardingErrors';
  import { isConnectionRestricted, canConnectTo, reloadToReach, pendingSyncSetup, clearPendingSyncSetup } from '../services/cspService';
  import { AccountRequestError, userAccountService } from '../services/userAccountService';
  import { prepareOwnVault, wayIn } from '../services/sealedConnect';
  import { generationToPass, lookAtAccount } from '../services/syncAccount';
  import { followUnlock } from '../services/unlockFollowUp';

  export let show = false;
  export let onClose: () => void = () => {};
  export let initialTab: 'general' | 'sync' | 'advanced' | null = null;
  export let onOpenNote: (noteId: string) => void = () => {};
  export let onOpenShortcutsHelp: () => void = () => {};

  let theme: Theme = $settings.theme;
  let layoutMode: 'auto' | 'mobile' | 'desktop' = $settings.layoutMode || 'auto';
  let fontSize: 'auto' | 'small' | 'medium' | 'large' = $settings.fontSize || 'auto';
  let autoLockTimeout = $settings.autoLockTimeout;
  let sortOrder = $settings.sortOrder;
  let language = $settings.language;
  let timezone = $settings.timezone || 'local';
  let rememberPassword = $settings.rememberPassword || false;
  let enabledSyntaxLanguages: string[] = $settings.enabledSyntaxLanguages || [];
  let defaultSyntaxLanguage: string = $settings.defaultSyntaxLanguage || 'markdown';
  let openLinksInNewTab: boolean = $settings.openLinksInNewTab ?? true;
  let vimMode: boolean = $settings.vimMode || false;
  let quickCommandsEnabled: boolean = $settings.quickCommandsEnabled ?? true;
  let quickCommandsList: QuickCommandConfig[] = $settings.quickCommandsList ?? DEFAULT_QUICK_COMMANDS;
  let persistSession: boolean = $settings.persistSession ?? false;
  let persistSessionTimeout: number = $settings.persistSessionTimeout ?? 30;
  let colorPalette = $settings.colorPalette || {};
  let tagColors = $settings.tagColors || {};
  let saving = false;
  let autoSaveReady = false;
  let autoSaveTimer: ReturnType<typeof setTimeout> | null = null;

  // Snapshot of settings values at mount time (or after save) for dirty-checking
  let settingsSnapshot: string = '';
  let fileInput: HTMLInputElement;
  let showDeleteConfirm = false;
  let showRememberPasswordWarning = false;
  let rememberPasswordConfirmInput = '';
  let rememberPasswordError = '';
  let showPersistSessionConfirm = false;
  let persistSessionConfirmInput = '';
  let persistSessionError = '';

  // Sync state
  let syncEndpoint = $settings.syncEndpoint || '';
  let syncStatus: SyncStatus | null = null;
  let syncing = false;
  let syncError = '';
  let deviceName = $settings.deviceName || 'My Device';
  let importing = false;
  let importProgress = { current: 0, total: 0 };
  let importResult: { imported: number; skipped: number; errors: string[]; attachments: number; tags: number } | null = null;

  // Multi-user registration state
  let registrationMode: 'select' | 'newUser' | 'existingUser' = 'select';
  let userEmail = '';
  let userPassword = '';
  let userPasswordConfirm = '';
  let notesPassword = '';
  let registeringUser = false;
  let registeringDevice = false;
  let registrationStep: 'email' | 'pending' | 'device' | 'complete' = 'email';
  let userRegistrationMessage = '';

  // User account management state
  let showAccountManagement = false;
  let accountEmail = '';
  let accountPassword = '';
  let loggingIn = false;
  let userSession: { sessionId: string; email: string; isAdmin: boolean } | null = null;
  let accountInfo: {
    email: string;
    noteCount: number;
    attachmentCount: number;
    storageUsedBytes: number;
    storageQuotaMb: number;
    createdAt: string;
    lastSyncAt: string | null;
  } | null = null;
  let loadingAccountInfo = false;
  let showDeleteServerNotesConfirm = false;
  let showDisconnectConfirm = false;

  // Keyboard shortcut recording
  let recordingShortcut: keyof KeyboardShortcuts | null = null;
  let recordingProblem: ShortcutProblem | null = null;
  let tempShortcuts: KeyboardShortcuts = { ...DEFAULT_KEYBOARD_SHORTCUTS, ...$settings.keyboardShortcuts };

  // Documentation and downloads
  let showDocumentation = false;
  let selectedArchitecture = detectArchitecture();
  // What importing does with a note already here; skip unless chosen otherwise
  let importStrategy: ImportStrategy = 'skip';
  let isCreatingBackup = false;

  // Progress modal state
  let showProgress = false;
  let progressTitle = '';
  let progressMessage = '';
  let progressCurrent = 0;
  let progressTotal = 0;

  // About tab stats
  let noteStats: { total: number; active: number; deleted: number; pinned: number; } | null = null;

  // Tab state
  type Tab = 'general' | 'editor' | 'colors' | 'keyboard' | 'sync' | 'advanced' | 'about';
  let currentTab: Tab = 'general';

  // Jump to a requested tab when the modal opens (e.g. vault health toast)
  $: if (show && initialTab) {
    currentTab = initialTab;
  }

  // What the account is can have changed since the app was unlocked
  let isLookedAt = false;
  $: if (show && !isLookedAt && !$isLocked) {
    isLookedAt = true;
    lookAgain();
  }
  $: if (!show) isLookedAt = false;

  async function lookAgain() {
    try {
      await lookAtAccount();
    } catch (error) {
      console.warn('Could not look at the account:', error);
    }
  }

  // Tabs configuration (reactive to pick up translations)
  $: settingsTabs = [
    { id: 'general', label: $_('settings.tabs.general') },
    { id: 'editor', label: $_('settings.tabs.editor') },
    { id: 'colors', label: $_('settings.tabs.colors') },
    { id: 'keyboard', label: $_('settings.tabs.keyboard') },
    { id: 'sync', label: $_('settings.tabs.sync') },
    { id: 'advanced', label: $_('settings.tabs.advanced') },
    { id: 'about', label: $_('settings.tabs.about') },
  ];

  // Detect user's architecture
  function detectArchitecture(): string {
    const userAgent = navigator.userAgent.toLowerCase();
    const platform = navigator.platform?.toLowerCase() || '';

    // macOS
    if (platform.includes('mac') || userAgent.includes('mac')) {
      return 'macos';
    }

    // Windows
    if (platform.includes('win') || userAgent.includes('windows')) {
      return 'windows';
    }

    // Linux - try to detect architecture
    if (platform.includes('linux') || userAgent.includes('linux')) {
      // Check for ARM
      if (userAgent.includes('aarch64') || userAgent.includes('arm64')) {
        return 'linux-arm64';
      }
      if (userAgent.includes('armv7') || userAgent.includes('armhf')) {
        return 'linux-armv7';
      }
      // Default to x64 for Linux
      return 'linux-x64';
    }

    // Can't detect
    return '';
  }

  const githubRepo = 'https://github.com/seesee/jottery';

  const architectures = [
    { value: 'macos', label: 'macOS (Universal)', url: `${githubRepo}/releases/latest/download/jottery-macos` },
    { value: 'windows', label: 'Windows (x64)', url: `${githubRepo}/releases/latest/download/jottery-windows.exe` },
    { value: 'linux-x64', label: 'Linux (x64)', url: `${githubRepo}/releases/latest/download/jottery-linux-x64` },
    { value: 'linux-arm64', label: 'Linux (ARM64)', url: `${githubRepo}/releases/latest/download/jottery-linux-arm64` },
    { value: 'linux-armv7', label: 'Linux (ARMv7)', url: `${githubRepo}/releases/latest/download/jottery-linux-armv7` },
    { value: 'html', label: 'HTML Client (zip)', url: `${githubRepo}/releases/latest/download/jottery-web.zip` },
  ];

  function handleDownload() {
    const arch = architectures.find(a => a.value === selectedArchitecture);
    if (arch) {
      window.open(arch.url, '_blank');
    }
  }

  // Apply theme when it changes
  $: applyTheme(theme);

  // This page load may be limited to the servers the vault already used, in which
  // case a new one can only be reached after a reload (see cspService)
  $: serverNeedsReload = show && !!syncEndpoint.trim() && !canConnectTo(syncEndpoint.trim());

  function handleReloadForServer() {
    reloadToReach({ endpoint: syncEndpoint.trim(), mode: registrationMode });
  }

  // After that reload, go on from where the user was
  $: if (show) {
    const pending = pendingSyncSetup();
    if (pending) {
      clearPendingSyncSetup();
      syncEndpoint = pending.endpoint;
      registrationMode = pending.mode;
    }
  }

  // Load sync status when modal opens
  $: if (show) {
    loadSyncStatus();
    // Reset temp shortcuts to current settings
    tempShortcuts = { ...DEFAULT_KEYBOARD_SHORTCUTS, ...$settings.keyboardShortcuts };
  }

  function applyTheme(selectedTheme: Theme) {
    if (typeof window === 'undefined') return;

    if (selectedTheme === 'dark') {
      document.documentElement.classList.add('dark');
    } else if (selectedTheme === 'light') {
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

  async function loadSyncStatus() {
    try {
      syncStatus = await syncService.getSyncStatus();

      // If sync is enabled, fetch device name from server
      if (syncStatus?.isEnabled && syncStatus.syncEndpoint) {
        try {
          const metadata = await syncRepository.getMetadata();
          if (metadata?.apiKey && !metadata.apiKey.startsWith('RESTORE:')) {
            const masterKey = keyManager.getMasterKey();
            if (masterKey) {
              const apiKeyEncrypted = JSON.parse(metadata.apiKey);
              const apiKey = await cryptoService.decryptText(apiKeyEncrypted, masterKey.key);
              const { getServerStatus } = await import('../services/syncClient');
              const serverStatus = await getServerStatus(syncStatus.syncEndpoint, apiKey);
              // Update local device name with server value
              if (serverStatus.deviceName) {
                deviceName = serverStatus.deviceName;
              }
            }
          }
        } catch (error) {
          console.warn('Failed to fetch device name from server:', error);
          // Fall back to local device name - not critical
        }
      }
    } catch (error) {
      console.error('Failed to load sync status:', error);
    }
  }

  // Multi-user registration flow
  async function handleRegisterUser() {
    if (serverNeedsReload) {
      syncError = $_('settings.syncSetup.reloadNeeded.message');
      return;
    }

    if (!syncEndpoint) {
      syncError = $_('unlock.connectExisting.errors.endpointRequired');
      return;
    }

    if (!userEmail.trim()) {
      syncError = $_('unlock.connectExisting.errors.emailRequired');
      return;
    }

    if (!userPassword.trim() || userPassword.length < 12) {
      syncError = $_('settings.syncSetup.errors.passwordTooShort');
      return;
    }

    if (isSamePassword(notesPassword, userPassword)) {
      syncError = $_('settings.syncSetup.notesPassword.mustDiffer');
      return;
    }

    registeringUser = true;
    syncError = '';
    try {
      // Check the notes password now, not after the user has waited for approval:
      // it wraps the encryption key stored on the server, so a wrong one would
      // lock every other device out.
      if (!notesPassword || !(await verifyUnlockPassword(notesPassword))) {
        syncError = $_('settings.syncSetup.notesPassword.incorrect');
        return;
      }

      const response = await authService.registerUser(syncEndpoint, userEmail, userPassword);

      userRegistrationMessage = response.message;

      if (response.status === 'pending_approval') {
        registrationStep = 'pending';
      } else if (response.status === 'approved') {
        // User is already approved, move to device registration
        registrationStep = 'device';
      }
    } catch (error) {
      console.error('User registration failed:', error);
      const errorMessage = error instanceof Error ? error.message : $_('settings.syncSetup.errors.registrationFailed');

      // The account exists, so this device is joining it, not creating it: it must
      // take the account's key rather than upload its own over the top.
      if (errorMessage.includes('Email already registered')) {
        registrationMode = 'existingUser';
        registrationStep = 'email';
        syncError = $_('settings.syncSetup.existingAccountDetected');
      } else {
        syncError = errorMessage;
      }
    } finally {
      registeringUser = false;
    }
  }

  async function handleRegisterDevice() {
    if (serverNeedsReload) {
      syncError = $_('settings.syncSetup.reloadNeeded.message');
      return;
    }

    if (!userEmail || !userPassword) {
      syncError = $_('settings.syncSetup.errors.credentialsRequired');
      return;
    }

    if (!deviceName.trim()) {
      syncError = $_('unlock.connectExisting.errors.deviceNameRequired');
      return;
    }

    if (!notesPassword) {
      syncError = $_('settings.syncSetup.notesPassword.required');
      return;
    }

    // Joining an account chooses neither password, so a match is warned about below.
    // Refusing would stop anyone who already has one adding a device.
    if (registrationMode !== 'existingUser' && isSamePassword(notesPassword, userPassword)) {
      syncError = $_('settings.syncSetup.notesPassword.mustDiffer');
      return;
    }

    registeringDevice = true;
    syncError = '';
    try {
      const response = await authService.registerDevice(
        syncEndpoint,
        userEmail,
        userPassword,
        deviceName.trim()
      );

      const way = await wayIn(syncEndpoint, response.apiKey, response.userId, notesPassword)
        .catch(error => { throw asOnboardingError(error); });
      if (way === 'firstKey' && !await verifyUnlockPassword(notesPassword)) {
        syncError = $_('settings.syncSetup.notesPassword.incorrect');
        return;
      }
      if (way === 'syncKey') registrationMode = 'existingUser';

      // A key on the account means this isn't the first device, whichever option was
      // picked. This runs before anything is saved, because uploading over that key
      // would lose it and the full sync below would push notes the account can't read.
      if (way === 'masterKey' && registrationMode === 'newUser' && await authService.getWrappedKey(syncEndpoint, response.apiKey)) {
        registrationMode = 'existingUser';
      }

      // For existing users: download the shared master key from the server.
      // This must happen BEFORE encrypting the API key, because onboarding replaces the local master key.
      // Only the notes password may open it. A failure must stop the flow: carrying on
      // would leave this device on a different master key from the rest of the
      // account, and its notes would be unreadable everywhere else.
      if (way !== 'masterKey') {
        await prepareOwnVault(notesPassword);
      } else if (registrationMode === 'existingUser') {
        try {
          await onboardFromServer(
            notesPassword,
            syncEndpoint,
            response.userId,
            response.apiKey,
            notesPassword
          );
          console.log('[SettingsModal] ✓ Onboarded from server via envelope encryption');
        } catch (onboardError) {
          console.error('[SettingsModal] Onboarding from server failed:', onboardError);
          throw asOnboardingError(onboardError);
        }
      }

      // Get master key (may have been replaced by onboardFromServer for existingUser)
      const masterKey = keyManager.getMasterKey();
      if (!masterKey) {
        throw new Error('Application is locked');
      }

      // Encrypt and store API key with the current master key
      const encryptedApiKey = await cryptoService.encryptText(response.apiKey, masterKey.key);

      // Save sync settings
      await syncRepository.updateMetadata({
        syncEnabled: true,
        syncEndpoint: syncEndpoint,
        apiKey: JSON.stringify(encryptedApiKey),
        clientId: response.clientId,
        userId: response.userId,
        userEmail: userEmail,
      });

      // Update settings store (including device name)
      settings.update(s => ({
        ...s,
        syncEndpoint,
        syncEnabled: true,
        deviceName: deviceName.trim(),
      }));

      await settingsRepository.update({ syncEndpoint, syncEnabled: true, deviceName: deviceName.trim() });

      // For new users (first device): store the wrapped master key on the server so other
      // devices can connect. It is wrapped with the notes password, which never leaves this
      // device. Failure is reported rather than swallowed, and the upload is retried
      // automatically the next time the app is unlocked.
      let keyUploadError = '';
      if (way !== 'masterKey') {
        await followUnlock(notesPassword);
      } else if (registrationMode === 'newUser') {
        try {
          await uploadWrappedKeyToServer(notesPassword);
          console.log('[SettingsModal] ✓ Wrapped master key uploaded to server');
        } catch (uploadError) {
          console.error('[SettingsModal] Wrapped key upload failed:', uploadError);
          keyUploadError =
            $_('settings.syncSetup.notesPassword.uploadFailed') +
            (uploadError instanceof Error ? ': ' + uploadError.message : '');
        }
      }

      // Reload status
      await loadSyncStatus();

      // Trigger full sync automatically
      const syncResult = await syncService.syncNow(true);
      if (syncResult.success) {
      } else {
        console.warn('[SettingsModal] ⚠️ Initial sync failed, but device is registered. Error:', syncResult.error);
      }

      registrationStep = 'complete';
      syncError = keyUploadError;

      if (isSamePassword(notesPassword, userPassword)) {
        toast.error($_('settings.syncSetup.notesPassword.matchesAccountWarning'));
      }
    } catch (error) {
      console.error('Device registration failed:', error);
      syncError = error instanceof Error ? error.message : $_('settings.syncSetup.errors.deviceRegistrationFailed');
    } finally {
      registeringDevice = false;
    }
  }

  /** Why this device doesn't get into the account, in the user's language */
  function asOnboardingError(error: unknown): Error {
    const specificError = onboardingErrorKey(error);
    return new Error(
      specificError
        ? $_(specificError)
        : $_('unlock.connectExisting.errors.onboardingFailed') + (error instanceof Error ? ': ' + error.message : '')
    );
  }

  function resetRegistrationFlow() {
    registrationMode = 'select';
    registrationStep = 'email';
    userEmail = '';
    userPassword = '';
    userPasswordConfirm = '';
    notesPassword = '';
    userRegistrationMessage = '';
    syncError = '';
  }

  /**
   * What the server said went wrong, or a network failure's own message. Undefined
   * when there is neither, so the caller can give a translated one.
   */
  function serverMessage(error: unknown): string | undefined {
    if (error instanceof AccountRequestError) return error.serverMessage;
    return error instanceof Error && error.message ? error.message : undefined;
  }

  // Account management functions
  async function handleAccountLogin() {
    if (serverNeedsReload) {
      syncError = $_('settings.syncSetup.reloadNeeded.message');
      return;
    }

    if (!syncEndpoint) {
      syncError = $_('unlock.connectExisting.errors.endpointRequired');
      return;
    }

    if (!accountEmail.trim() || !accountPassword.trim()) {
      syncError = $_('settings.syncSetup.errors.credentialsRequired');
      return;
    }

    loggingIn = true;
    syncError = '';
    try {
      userSession = await userAccountService.login(syncEndpoint, accountEmail, accountPassword);

      // Older clients never stopped these matching. Warn, but don't block: the vault
      // is still usable, and a password change on this device fixes it.
      if (await verifyUnlockPassword(accountPassword)) {
        toast.error($_('settings.syncSetup.notesPassword.matchesAccountWarning'));
      }

      // Fetch account info
      await fetchAccountInfo();
    } catch (error) {
      console.error('Account login failed:', error);
      syncError = serverMessage(error) ?? $_('settings.syncSetup.errors.loginFailed');
    } finally {
      loggingIn = false;
    }
  }

  async function fetchAccountInfo() {
    if (!userSession || !syncEndpoint) return;

    loadingAccountInfo = true;
    syncError = '';
    try {
      accountInfo = await userAccountService.getAccount(syncEndpoint, userSession.sessionId);
    } catch (error) {
      console.error('Failed to fetch account info:', error);
      syncError = serverMessage(error) ?? $_('settings.syncSetup.errors.accountInfoFailed');
    } finally {
      loadingAccountInfo = false;
    }
  }

  async function handleDeleteAllNotes() {
    if (!userSession || !syncEndpoint) return;

    syncError = '';
    try {
      await userAccountService.deleteAllNotes(syncEndpoint, userSession.sessionId, await generationToPass());

      // Refresh account info
      await fetchAccountInfo();

      showDeleteServerNotesConfirm = false;
    } catch (error) {
      console.error('Failed to delete notes:', error);
      syncError = $_('settings.syncSetup.errors.deleteNotesFailed');
    }
    // Also after a failure: the reply can be lost, and then only the server knows
    await lookAgain();
  }

  async function handleDisconnect() {
    try {
      // While the server can still be reached: disconnecting may reload the page
      endAccountSession();

      const { revoked } = await syncService.disconnect();
      if (!revoked) {
        toast.error($_('settings.syncTab.disconnectNotRevoked'));
      }

      // Connections are limited to the old server for this page load, and only a
      // reload can lift that, so a new server couldn't be reached otherwise
      if (isConnectionRestricted()) {
        window.location.reload();
        return;
      }

      // Reset UI state
      syncStatus = null;
      syncEndpoint = '';
      userSession = null;
      accountInfo = null;
      registrationMode = 'select';
      registrationStep = 'email';
      showDisconnectConfirm = false;
      // Refresh sync status
      syncStatus = await syncService.getSyncStatus();
    } catch (error) {
      console.error('Failed to disconnect:', error);
      syncError = error instanceof Error ? error.message : $_('settings.syncSetup.errors.disconnectFailed');
    }
  }

  /** Forget the account session, and end it on the server so it isn't left open */
  function endAccountSession() {
    if (userSession && syncEndpoint) {
      void userAccountService.logout(syncEndpoint, userSession.sessionId);
    }
    userSession = null;
    accountInfo = null;
    accountPassword = '';
  }

  function handleAccountLogout() {
    endAccountSession();
    showAccountManagement = false;
    syncError = '';
  }

  // Closing settings is the last the user sees of the session, so it ends there
  $: if (!show && userSession) {
    endAccountSession();
  }

  onDestroy(endAccountSession);

  async function handleSyncNow() {
    syncing = true;
    syncError = '';
    try {
      // Normal sync - only push notes that need syncing
      const result = await syncService.syncNow();
      if (result.success) {
        await loadSyncStatus();
      } else {
        // A stop has a card of its own above this, in words
        syncError = $syncStopped ? '' : result.error || $_('settings.syncSetup.errors.syncFailed');
      }
    } catch (error) {
      console.error('Sync failed:', error);
      syncError = error instanceof Error ? error.message : $_('settings.syncSetup.errors.syncFailed');
    } finally {
      syncing = false;
    }
  }

  async function handleFullSync() {
    syncing = true;
    syncError = '';
    try {
      // Full sync - push ALL notes regardless of sync status
      const result = await syncService.syncNow(true);
      if (result.success) {
        await loadSyncStatus();
      } else {
        // A stop has a card of its own above this, in words
        syncError = $syncStopped ? '' : result.error || $_('settings.syncSetup.errors.syncFailed');
      }
    } catch (error) {
      console.error('Full sync failed:', error);
      syncError = error instanceof Error ? error.message : $_('settings.syncSetup.errors.syncFailed');
    } finally {
      syncing = false;
    }
  }

  async function handleToggleSyncFeature(enabled: boolean) {
    try {

      // Update settings
      await settingsRepository.update({
        syncEnabled: enabled,
      });

      // Update sync metadata to keep in sync with settings
      await syncRepository.updateMetadata({
        syncEnabled: enabled,
      });

      // Update local state
      settings.update(s => ({
        ...s,
        syncEnabled: enabled,
      }));

      // If disabling, stop auto-sync and disconnect SSE
      if (!enabled) {
        syncService.disableAutoSync();
        syncService.disconnectFromSyncEvents();
      }

      // Switched off, this page was limited to its own site. A server registered
      // earlier can only be reached again after a reload.
      if (enabled) {
        const registered = (await syncRepository.getMetadata())?.syncEndpoint;
        if (registered && !canConnectTo(registered)) {
          window.location.reload();
          return;
        }
      }

    } catch (error) {
      console.error('Failed to toggle sync feature:', error);
      syncError = error instanceof Error ? error.message : $_('settings.syncSetup.errors.toggleFailed');
    }
  }

  function startRecording(shortcutName: keyof KeyboardShortcuts) {
    recordingShortcut = shortcutName;
    recordingProblem = null;

    const stopRecording = () => {
      recordingShortcut = null;
      window.removeEventListener('keydown', handleKeyDown, { capture: true });
    };

    const handleKeyDown = (e: KeyboardEvent) => {
      // Prevent default browser behavior
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();

      // Escape cancels, and has to be caught here: this is where keys get recorded
      if (e.key === 'Escape') {
        recordingProblem = null;
        stopRecording();
        return;
      }

      // Ignore just modifier keys by themselves
      if (['Control', 'Alt', 'Shift', 'Meta', 'Command'].includes(e.key)) {
        return;
      }

      // Capture the exact modifiers that are pressed
      // On Mac, support both Cmd (metaKey) and Ctrl (ctrlKey) as "Ctrl"
      // On Windows/Linux, just use Ctrl (ctrlKey)
      const hasCtrl = e.metaKey || e.ctrlKey;
      const hasAlt = e.altKey;
      const hasShift = e.shiftKey;

      // Normalize key to lowercase to handle Shift properly
      // e.g., Shift+R gives 'R', but we want to store 'r'
      const normalizedKey = e.key.length === 1 ? e.key.toLowerCase() : e.key;

      // Explicitly set all modifiers
      // This ensures Ctrl+N is different from Ctrl+Alt+N
      const newShortcut: KeyboardShortcut = {
        key: normalizedKey,
        ctrl: hasCtrl || undefined,
        alt: hasAlt || undefined,
        shift: hasShift || undefined,
      };

      // Keep listening: the user can press something else
      recordingProblem = shortcutProblem(shortcutName, newShortcut);
      if (recordingProblem) {
        return;
      }

      tempShortcuts = {
        ...tempShortcuts,
        [shortcutName]: newShortcut,
      };

      stopRecording();
    };

    // Use capture phase to intercept before browser shortcuts
    window.addEventListener('keydown', handleKeyDown, { capture: true, passive: false });
  }

  function resetShortcuts() {
    tempShortcuts = { ...DEFAULT_KEYBOARD_SHORTCUTS };
  }

  async function handleSave() {
    if (saving) return;
    saving = true;
    try {
      await settingsRepository.update({
        theme,
        layoutMode,
        fontSize,
        autoLockTimeout,
        sortOrder,
        language,
        timezone,
        rememberPassword,
        keyboardShortcuts: tempShortcuts,
        enabledSyntaxLanguages,
        defaultSyntaxLanguage,
        openLinksInNewTab,
        vimMode,
        quickCommandsEnabled,
        quickCommandsList,
        persistSession,
        persistSessionTimeout,
        colorPalette,
        tagColors,
      });

      // Update store
      settings.update(s => ({
        ...s,
        theme,
        layoutMode,
        fontSize,
        autoLockTimeout,
        sortOrder,
        language,
        timezone,
        rememberPassword,
        keyboardShortcuts: tempShortcuts,
        enabledSyntaxLanguages,
        defaultSyntaxLanguage,
        openLinksInNewTab,
        vimMode,
        quickCommandsEnabled,
        quickCommandsList,
        persistSession,
        persistSessionTimeout,
        colorPalette,
        tagColors,
      }));

      await tick();
    } catch (error) {
      console.error('Failed to save settings:', error);
      toast.error($_('settings.settingsSaveFailed', { values: { error: error instanceof Error ? error.message : String(error) } }));
    } finally {
      saving = false;
    }
  }

  // Capture a JSON snapshot of all auto-saveable settings for dirty-checking
  function captureSettingsSnapshot(): string {
    return JSON.stringify([
      theme, layoutMode, fontSize, autoLockTimeout, sortOrder, language, timezone,
      rememberPassword, enabledSyntaxLanguages, defaultSyntaxLanguage, openLinksInNewTab,
      vimMode, quickCommandsEnabled, quickCommandsList, persistSession, persistSessionTimeout,
      colorPalette, tagColors, tempShortcuts,
    ]);
  }

  // Remember Password and Persist Session only count once their password is
  // confirmed, and the confirm handlers save them. Auto-saving the switch first
  // would leave them on with no password behind them: Persist Session would read
  // as expired and lock the app at the next mouse move.
  $: confirmingPasswordOption = showRememberPasswordWarning || showPersistSessionConfirm;

  // Auto-save: debounced save that fires when settings change
  function scheduleAutoSave() {
    if (!autoSaveReady) return;
    if (autoSaveTimer) clearTimeout(autoSaveTimer);
    autoSaveTimer = setTimeout(async () => {
      if (confirmingPasswordOption) return;
      await handleSave();
      settingsSnapshot = captureSettingsSnapshot();
    }, 500);
  }

  // Watch all auto-saveable settings and trigger debounced save only when dirty
  $: if (autoSaveReady && !confirmingPasswordOption) {
    // Reference all tracked variables so Svelte registers dependencies
    const currentSnapshot = JSON.stringify([
      theme, layoutMode, fontSize, autoLockTimeout, sortOrder, language, timezone,
      rememberPassword, enabledSyntaxLanguages, defaultSyntaxLanguage, openLinksInNewTab,
      vimMode, quickCommandsEnabled, quickCommandsList, persistSession, persistSessionTimeout,
      colorPalette, tagColors, tempShortcuts,
    ]);
    if (currentSnapshot !== settingsSnapshot) {
      scheduleAutoSave();
    }
  }

  function handleDeleteDatabase() {
    showDeleteConfirm = true;
  }

  async function confirmDeleteDatabase() {
    showDeleteConfirm = false;
    try {
      await deleteAllLocalData();

      // Lock the app and reload
      isLocked.set(true);
      window.location.reload();
    } catch (error) {
      console.error('Failed to delete database:', error);
      toast.error($_('settings.deleteDatabaseFailed', { values: { error: error instanceof Error ? error.message : String(error) } }));
    }
  }

  function handleRememberPasswordToggle() {
    if (rememberPassword) {
      // Just enabled (value is now true) - show warning
      showRememberPasswordWarning = true;
    } else {
      // Just disabled (value is now false) - clear stored password and lock
      handleDisableRememberPassword();
    }
  }

  function handlePersistSessionToggle() {
    if (persistSession) {
      // Just enabled (value is now true) - show confirmation to get password
      showPersistSessionConfirm = true;
    } else {
      // Just disabled (value is now false) - clear session storage
      settings.update(s => ({ ...s, persistSession: false }));
      sessionStorageService.clear();
    }
  }

  async function confirmEnablePersistSession() {
    if (!persistSessionConfirmInput) {
      persistSessionError = $_('settings.rememberPasswordModal.passwordPlaceholder');
      return;
    }

    persistSessionError = '';

    try {
      if (!(await verifyUnlockPassword(persistSessionConfirmInput))) {
        persistSessionError = $_('unlock.incorrectPassword');
        persistSessionConfirmInput = '';
        persistSession = false;
        return;
      }

      // Password is correct! Store it in session storage. If that fails the option
      // would do nothing, so it isn't switched on.
      if (!sessionStorageService.store(persistSessionConfirmInput)) {
        persistSessionError = $_('settings.persistSessionUnavailable');
        persistSessionConfirmInput = '';
        persistSession = false;
        return;
      }

      // Save the setting immediately to persist it
      await settingsRepository.update({ persistSession: true, persistSessionTimeout });
      settings.update(s => ({ ...s, persistSession: true, persistSessionTimeout }));

      // Close modal and clear input
      showPersistSessionConfirm = false;
      persistSessionConfirmInput = '';
      persistSession = true;
    } catch (error) {
      console.error('Failed to enable Persist Session:', error);
      persistSessionError = saveFailedMessage(error);
      persistSessionConfirmInput = '';
      persistSession = false;
    }
  }

  function cancelEnablePersistSession() {
    showPersistSessionConfirm = false;
    persistSession = false;
    persistSessionConfirmInput = '';
    persistSessionError = '';
  }

  async function confirmEnableRememberPassword() {
    if (!rememberPasswordConfirmInput) {
      rememberPasswordError = $_('settings.rememberPasswordModal.passwordPlaceholder');
      return;
    }

    rememberPasswordError = '';

    try {
      if (!(await verifyUnlockPassword(rememberPasswordConfirmInput))) {
        rememberPasswordError = $_('unlock.incorrectPassword');
        rememberPasswordConfirmInput = '';
        rememberPassword = false;
        return;
      }

      // Password is correct! Store it
      await passwordStorageService.store(rememberPasswordConfirmInput);

      // Save the setting immediately to persist it
      await settingsRepository.update({ rememberPassword: true });
      settings.update(s => ({ ...s, rememberPassword: true }));

      // Close modal and clear input
      showRememberPasswordWarning = false;
      rememberPasswordConfirmInput = '';
      rememberPassword = true;
    } catch (error) {
      console.error('Failed to enable Remember Password:', error);
      rememberPasswordError = saveFailedMessage(error);
      rememberPasswordConfirmInput = '';
      rememberPassword = false;
    }
  }

  function cancelEnableRememberPassword() {
    showRememberPasswordWarning = false;
    rememberPassword = false;
    rememberPasswordConfirmInput = '';
    rememberPasswordError = '';
  }

  function saveFailedMessage(error: unknown): string {
    const detail = error instanceof Error ? error.message : String(error);
    return $_('settings.settingsSaveFailed', { values: { error: detail } });
  }

  async function handleDisableRememberPassword() {
    rememberPassword = false;

    // Clear stored password
    await passwordStorageService.clear();

    // Save the setting immediately to persist it
    try {
      await settingsRepository.update({ rememberPassword: false });
      settings.update(s => ({ ...s, rememberPassword: false }));
    } catch (error) {
      console.error('Failed to save disabled setting:', error);
    }

    // Lock the application
    lock();
    isLocked.set(true);
  }

  $: backdropHandler = createBackdropHandler(onClose);

  async function loadNoteStats() {
    try {
      noteStats = await noteService.getStats();
    } catch (error) {
      console.error('Failed to load note stats:', error);
      noteStats = null;
    }
  }

  // Load stats when switching to About tab
  $: if (currentTab === 'about' && show && !noteStats) {
    loadNoteStats();
  }

  async function handleExport() {
    try {
      showProgress = true;
      progressTitle = $_('progress.export');
      progressMessage = '';
      progressCurrent = 0;
      progressTotal = 0;

      const data = await exportAllNotes((progress) => {
        if (progress.total) progressTotal = progress.total;
        if (progress.current) progressCurrent = progress.current;
      });
      await downloadExport(data);
      if (data.skipped) {
        toast.error($_('settings.exportIncomplete', { values: {
          notes: String(data.skipped.notes),
          attachments: String(data.skipped.attachments),
        } }));
      }
    } catch (error) {
      console.error('Failed to export notes:', error);
      toast.error($_('settings.exportFailed', { values: { error: error instanceof Error ? error.message : String(error) } }));
    } finally {
      showProgress = false;
    }
  }

  async function handleCreateBackup() {
    isCreatingBackup = true;
    showProgress = true;
    progressTitle = $_('progress.backup');
    progressMessage = '';
    progressCurrent = 0;
    progressTotal = 0;

    try {
      const backup = await createBackupFile((progress) => {
        if (progress.total) progressTotal = progress.total;
        if (progress.current) progressCurrent = progress.current;
        // Show phase-specific message
        if (progress.phase === 'loading' && progress.item === 'attachments') {
          progressMessage = $_('backup.loadingAttachments');
        } else if (progress.phase === 'encrypting') {
          progressMessage = $_('backup.encrypting');
        }
      });
      downloadBackupFile(backup);
      // Record the backup to reset counters and hide reminder
      await backupSchedulerService.recordBackup();
      toast.success($_('backup.created'));
    } catch (error) {
      console.error('Failed to create backup:', error);
      toast.error($_('backup.failed', { values: { error: error instanceof Error ? error.message : String(error) } }));
    } finally {
      isCreatingBackup = false;
      showProgress = false;
    }
  }

  async function handleImport() {
    fileInput.click();
  }

  async function handleFileSelect(event: Event) {
    const target = event.target as HTMLInputElement;
    const file = target.files?.[0];
    if (!file) return;

    try {
      importing = true;
      importProgress = { current: 0, total: 0 };
      importResult = null;

      const data = await parseImportFile(file);
      importProgress.total = data.notes.length;

      const result = await importNotes(data, importStrategy, (current, total) => {
        importProgress = { current, total };
      });

      await reloadNotes($settings.sortOrder);

      // Store result for display in modal
      importResult = {
        imported: result.imported,
        skipped: result.skipped,
        errors: result.errors,
        attachments: result.attachments,
        tags: result.tags.size,
      };
    } catch (error) {
      console.error('Failed to import notes:', error);
      toast.error($_('settings.importFailed', { values: { error: error instanceof Error ? error.message : String(error) } }));
      importing = false;
      importProgress = { current: 0, total: 0 };
    } finally {
      // Clear file input
      target.value = '';
    }
  }

  function closeImportModal() {
    importing = false;
    importProgress = { current: 0, total: 0 };
    importResult = null;
  }

  // Handle Escape key to close modal
  function handleKeyDown(event: KeyboardEvent) {
    if (show && event.key === 'Escape') {
      // Check if any child modal is open by checking our state flags
      const hasOpenChildModal = showDeleteConfirm ||
        showRememberPasswordWarning ||
        showPersistSessionConfirm ||
        showDeleteServerNotesConfirm ||
        showDisconnectConfirm ||
        showDocumentation ||
        importing;

      // Only close settings modal if no child modal is open
      if (!hasOpenChildModal) {
        event.preventDefault();
        onClose();
      }
    }
  }

  onMount(async () => {
    // Check if current server offers sync and use as default
    if (!syncEndpoint && typeof window !== 'undefined') {
      // The site the app was opened from is the usual place for its sync server
      if (await userAccountService.offersSync(window.location.origin)) {
        syncEndpoint = window.location.origin;
      }
    }

    // Enable auto-save after initial reactive updates have settled
    await tick();
    settingsSnapshot = captureSettingsSnapshot();
    autoSaveReady = true;
  });

</script>

{#if show}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-0 tablet:p-4"
    on:click={backdropHandler}
    on:keydown={handleKeyDown}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    use:modal={{ onEscape: onClose }}
  >
    <div class="bg-white dark:bg-gray-800 w-full h-full tablet:h-auto tablet:max-w-2xl tablet:rounded-lg shadow-xl tablet:max-h-[90vh] flex flex-col">
      <!-- Header -->
      <div class="border-b border-gray-200 dark:border-gray-700 p-4 flex items-center justify-between flex-shrink-0">
        <h2 class="text-xl font-bold text-gray-900 dark:text-white">{$_('settings.title')}</h2>
        <button
          on:click={onClose}
          class="min-h-11 min-w-11 p-3 -m-2 active:bg-gray-100 dark:active:bg-gray-700 rounded-md transition-colors text-gray-500 dark:text-gray-400"
          aria-label={$_('settings.closeLabel')}
        >
          ✕
        </button>
      </div>

      <!-- Tab Navigation and Content -->
      <TabContainer tabs={settingsTabs} bind:currentTab ariaLabel={$_('settings.title')}>
        <div class="p-6 space-y-6">
        <!-- GENERAL TAB -->
        {#if currentTab === 'general'}
          <GeneralTab
            bind:theme
            bind:layoutMode
            bind:fontSize
            bind:autoLockTimeout
            bind:sortOrder
            bind:language
            bind:timezone
            bind:rememberPassword
            bind:openLinksInNewTab
            bind:persistSession
            bind:persistSessionTimeout
            onRememberPasswordToggle={handleRememberPasswordToggle}
            onPersistSessionToggle={handlePersistSessionToggle}
          />
        {/if}

        <!-- EDITOR TAB -->
        {#if currentTab === 'editor'}
          <EditorTab bind:enabledSyntaxLanguages bind:defaultSyntaxLanguage bind:vimMode bind:quickCommandsEnabled bind:quickCommandsList />
        {/if}

        <!-- COLORS TAB -->
        {#if currentTab === 'colors'}
          <ColorsTab bind:colorPalette bind:tagColors />
        {/if}

        <!-- KEYBOARD SHORTCUTS TAB -->
        {#if currentTab === 'keyboard'}
          <KeyboardTab
            bind:tempShortcuts
            bind:recordingShortcut
            {recordingProblem}
            onStartRecording={startRecording}
            onResetShortcuts={resetShortcuts}
            {onOpenShortcutsHelp}
          />
        {/if}

        <!-- SYNC TAB -->
        {#if currentTab === 'sync'}
          <SyncTab
            syncFeatureEnabled={$settings.syncEnabled}
            onToggleSyncFeature={handleToggleSyncFeature}
            bind:syncStatus
            bind:syncEndpoint
            bind:deviceName
            bind:syncing
            bind:syncError
            bind:registrationMode
            bind:registrationStep
            bind:userEmail
            bind:userPassword
            bind:userPasswordConfirm
            bind:notesPassword
            bind:registeringUser
            bind:registeringDevice
            bind:userRegistrationMessage
            bind:showAccountManagement
            bind:accountEmail
            bind:accountPassword
            bind:loggingIn
            bind:userSession
            bind:accountInfo
            bind:loadingAccountInfo
            {serverNeedsReload}
            onReloadForServer={handleReloadForServer}
            onRegisterUser={handleRegisterUser}
            onRegisterDevice={handleRegisterDevice}
            onResetRegistrationFlow={resetRegistrationFlow}
            onSyncNow={handleSyncNow}
            onFullSync={handleFullSync}
            onAccountLogin={handleAccountLogin}
            onAccountLogout={handleAccountLogout}
            onShowDeleteServerNotesConfirm={() => showDeleteServerNotesConfirm = true}
            onShowDisconnectConfirm={() => showDisconnectConfirm = true}
          />
        {/if}

        <!-- ADVANCED TAB -->
        {#if currentTab === 'advanced'}
          <AdvancedTab
            {onOpenNote}
            bind:selectedArchitecture
            bind:importStrategy
            onExport={handleExport}
            onImport={handleImport}
            onDownload={handleDownload}
            onDeleteDatabase={handleDeleteDatabase}
            onCreateBackup={handleCreateBackup}
            {isCreatingBackup}
          />
        {/if}

        <!-- ABOUT TAB -->
        {#if currentTab === 'about'}
          <AboutTab
            onShowDocumentation={() => showDocumentation = true}
            onClose={onClose}
            stats={noteStats}
            notes={$notes}
          />
        {/if}
        </div>
      </TabContainer>

      <!-- Footer -->
      <div class="border-t border-gray-200 dark:border-gray-700 p-4 flex justify-between items-center flex-shrink-0">
        <span class="text-xs text-gray-400 dark:text-gray-500">
          {saving ? $_('settings.saving') : $_('settings.autoSaved')}
        </span>
        <button
          on:click={onClose}
          class="px-4 py-2.5 min-h-11 bg-blue-600 active:bg-blue-700 text-white font-medium rounded-md transition-colors"
          data-testid="btn-settings-close"
        >
          {$_('common.close')}
        </button>
      </div>
    </div>

    <!-- Hidden file input for import -->
    <input
      bind:this={fileInput}
      type="file"
      accept=".json"
      on:change={handleFileSelect}
      class="hidden"
    />
  </div>

  <!-- Delete Database Confirmation Modal -->
  <ConfirmModal
    show={showDeleteConfirm}
    title={$_('confirm.deleteAllData.title')}
    message={$_('confirm.deleteAllData.message')}
    confirmText={$_('confirm.deleteAllData.confirmButton')}
    cancelText={$_('confirm.deleteAllData.cancelButton')}
    confirmClass="bg-red-600 hover:bg-red-700"
    requireTextMatch={$_('confirm.deleteKeyword')}
    onConfirm={confirmDeleteDatabase}
    onCancel={() => showDeleteConfirm = false}
  />

  <!-- Delete Server Notes Confirmation Modal -->
  <ConfirmModal
    show={showDeleteServerNotesConfirm}
    title={$_('confirm.deleteServerNotes.title')}
    message={$_('confirm.deleteServerNotes.message')}
    confirmText={$_('confirm.deleteServerNotes.confirmButton')}
    cancelText={$_('confirm.deleteServerNotes.cancelButton')}
    confirmClass="bg-red-600 hover:bg-red-700"
    requireTextMatch={$_('confirm.deleteKeyword')}
    onConfirm={handleDeleteAllNotes}
    onCancel={() => showDeleteServerNotesConfirm = false}
  />

  <!-- Disconnect Sync Server Confirmation Modal -->
  <ConfirmModal
    show={showDisconnectConfirm}
    title={$_('confirm.disconnectSync.title')}
    message={$_('confirm.disconnectSync.message')}
    confirmText={$_('confirm.disconnectSync.confirmButton')}
    cancelText={$_('confirm.disconnectSync.cancelButton')}
    confirmClass="bg-red-600 hover:bg-red-700"
    onConfirm={handleDisconnect}
    onCancel={() => showDisconnectConfirm = false}
  />

  <!-- Remember Password Warning Modal -->
  {#if showRememberPasswordWarning}
    <div
      class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4"
      role="dialog"
      aria-modal="true"
      tabindex="-1"
      use:modal={{ onEscape: cancelEnableRememberPassword }}
    >
      <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl max-w-md w-full p-6">
        <h3 class="text-xl font-bold text-orange-600 dark:text-orange-400 mb-4">
          {$_('settings.rememberPasswordModal.title')}
        </h3>

        <div class="mb-4 text-sm text-gray-700 dark:text-gray-300 space-y-2">
          <p class="font-semibold">
            {$_('settings.rememberPasswordModal.insecureWarning')}
          </p>
          <ul class="list-disc list-inside space-y-1 text-gray-600 dark:text-gray-400">
            <li>{$_('settings.rememberPasswordModal.riskDevice')}</li>
            <li>{$_('settings.rememberPasswordModal.riskExtensions')}</li>
            <li>{$_('settings.rememberPasswordModal.riskCache')}</li>
            <li>{$_('settings.rememberPasswordModal.riskAutolock')}</li>
          </ul>
          <p class="font-semibold text-orange-700 dark:text-orange-300">
            {$_('settings.rememberPasswordModal.confirmWarning')}
          </p>
        </div>

        <div class="mb-4">
          <label for="remember-password-confirm" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
            {$_('settings.rememberPasswordModal.confirmPassword')}
          </label>
          <PasswordInput
            id="remember-password-confirm"
            bind:value={rememberPasswordConfirmInput}
            on:keydown={(e) => e.detail.key === 'Enter' && confirmEnableRememberPassword()}
            placeholder="{$_('settings.rememberPasswordModal.passwordPlaceholder')}"
            className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-orange-500"
          />
          {#if rememberPasswordError}
            <p class="mt-2 text-sm text-red-600 dark:text-red-400">{rememberPasswordError}</p>
          {/if}
        </div>

        <div class="flex gap-3 justify-end">
          <button
            on:click={cancelEnableRememberPassword}
            class="px-4 py-2 text-gray-700 dark:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700 rounded-md transition-colors"
          >
            {$_('settings.rememberPasswordModal.cancelButton')}
          </button>
          <button
            on:click={confirmEnableRememberPassword}
            class="px-4 py-2 bg-orange-600 hover:bg-orange-700 text-white font-medium rounded-md transition-colors"
          >
            {$_('settings.rememberPasswordModal.enableButton')}
          </button>
        </div>
      </div>
    </div>
  {/if}

  <!-- Persist Session Confirmation Modal -->
  {#if showPersistSessionConfirm}
    <div
      class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4"
      role="dialog"
      aria-modal="true"
      tabindex="-1"
      use:modal={{ onEscape: cancelEnablePersistSession }}
    >
      <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl max-w-md w-full p-6">
        <h3 class="text-xl font-bold text-blue-600 dark:text-blue-400 mb-4">
          🔄 {$_('settings.persistSession')}
        </h3>

        <div class="mb-4 text-sm text-gray-700 dark:text-gray-300 space-y-2">
          <p>
            {$_('settings.persistSessionDescription')}
          </p>
          <p class="text-blue-700 dark:text-blue-300">
            {$_('settings.persistSessionNote')}
          </p>
        </div>

        <div class="mb-4">
          <label for="persist-session-confirm" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
            {$_('settings.persistSessionModal.confirmPassword')}
          </label>
          <PasswordInput
            id="persist-session-confirm"
            bind:value={persistSessionConfirmInput}
            on:keydown={(e) => e.detail.key === 'Enter' && confirmEnablePersistSession()}
            placeholder="{$_('settings.rememberPasswordModal.passwordPlaceholder')}"
            className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
          />
          {#if persistSessionError}
            <p class="mt-2 text-sm text-red-600 dark:text-red-400">{persistSessionError}</p>
          {/if}
        </div>

        <div class="flex gap-3 justify-end">
          <button
            on:click={cancelEnablePersistSession}
            class="px-4 py-2 text-gray-700 dark:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700 rounded-md transition-colors"
          >
            {$_('common.cancel')}
          </button>
          <button
            on:click={confirmEnablePersistSession}
            class="px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white font-medium rounded-md transition-colors"
          >
            {$_('settings.persistSessionModal.enableButton')}
          </button>
        </div>
      </div>
    </div>
  {/if}

  <!-- Progress Modal for backup/export operations -->
  <ProgressModal
    show={showProgress}
    title={progressTitle}
    message={progressMessage}
    current={progressCurrent}
    total={progressTotal}
  />
{/if}

<!-- Import Progress Modal -->
{#if importing}
  <div
    class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    use:modal={{ onEscape: importResult ? closeImportModal : undefined }}
  >
    <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl p-6 max-w-md w-full mx-4">
      <h3 class="text-lg font-semibold mb-4 text-gray-900 dark:text-white">
        {importResult ? $_('settings.importDialog.complete') : $_('settings.importDialog.importing')}
      </h3>

      {#if importResult}
        <!-- Results Summary -->
        <div class="space-y-4">
          <!-- Success icon -->
          <div class="flex justify-center">
            <div class="rounded-full bg-green-100 dark:bg-green-900 p-3">
              <svg class="w-8 h-8 text-green-600 dark:text-green-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 13l4 4L19 7"></path>
              </svg>
            </div>
          </div>

          <!-- Statistics -->
          <div class="bg-gray-50 dark:bg-gray-900 rounded-lg p-4 space-y-2">
            <div class="flex justify-between text-sm">
              <span class="text-gray-600 dark:text-gray-400">{$_('settings.importDialog.notesImported')}</span>
              <span class="font-semibold text-gray-900 dark:text-white">{importResult.imported}</span>
            </div>
            {#if importResult.skipped > 0}
              <div class="flex justify-between text-sm">
                <span class="text-gray-600 dark:text-gray-400">{$_('settings.importDialog.notesSkipped')}</span>
                <span class="font-semibold text-gray-900 dark:text-white">{importResult.skipped}</span>
              </div>
            {/if}
            {#if importResult.attachments > 0}
              <div class="flex justify-between text-sm">
                <span class="text-gray-600 dark:text-gray-400">{$_('settings.importDialog.attachmentsImported')}</span>
                <span class="font-semibold text-gray-900 dark:text-white">{importResult.attachments}</span>
              </div>
            {/if}
            {#if importResult.tags > 0}
              <div class="flex justify-between text-sm">
                <span class="text-gray-600 dark:text-gray-400">{$_('settings.importDialog.uniqueTags')}</span>
                <span class="font-semibold text-gray-900 dark:text-white">{importResult.tags}</span>
              </div>
            {/if}
          </div>

          <!-- Errors -->
          {#if importResult.errors.length > 0}
            <div class="bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-800 rounded-lg p-3">
              <p class="text-sm font-medium text-red-800 dark:text-red-300 mb-2">
                {$_('settings.importDialog.errorsOccurred', { values: { count: importResult.errors.length, plural: importResult.errors.length > 1 ? 's' : '' } })}
              </p>
              <div class="max-h-32 overflow-y-auto space-y-1">
                {#each importResult.errors as error}
                  <p class="text-xs text-red-700 dark:text-red-400">{error}</p>
                {/each}
              </div>
            </div>
          {/if}

          <!-- Close button -->
          <button
            on:click={closeImportModal}
            class="w-full px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-md transition-colors"
            data-testid="btn-import-done"
          >
            {$_('settings.importDialog.done')}
          </button>
        </div>
      {:else}
        <!-- Progress indicator -->
        <div class="space-y-4">
          <!-- Progress bar -->
          <div class="relative pt-1">
            <div class="flex items-center justify-between mb-2">
              <span class="text-sm font-medium text-gray-700 dark:text-gray-300">
                {#if importProgress.total > 0}
                  {$_('settings.importDialog.processingNotes', { values: { current: importProgress.current, total: importProgress.total } })}
                {:else}
                  {$_('settings.importDialog.readingFile')}
                {/if}
              </span>
              {#if importProgress.total > 0}
                <span class="text-sm font-medium text-gray-700 dark:text-gray-300">
                  {Math.round((importProgress.current / importProgress.total) * 100)}%
                </span>
              {/if}
            </div>
            <div class="overflow-hidden h-2 text-xs flex rounded bg-gray-200 dark:bg-gray-700">
              <div
                class="shadow-none flex flex-col text-center whitespace-nowrap text-white justify-center bg-blue-600 transition-all duration-300"
                style="width: {importProgress.total > 0 ? (importProgress.current / importProgress.total) * 100 : 0}%"
              ></div>
            </div>
          </div>

          <!-- Spinner for indeterminate state -->
          {#if importProgress.total === 0}
            <div class="flex justify-center">
              <div class="animate-spin rounded-full h-8 w-8 border-b-2 border-blue-600"></div>
            </div>
          {/if}

          <p class="text-sm text-gray-600 dark:text-gray-400 text-center">
            {$_('settings.importDialog.pleaseWait')}
          </p>
        </div>
      {/if}
    </div>
  </div>
{/if}

<!-- Documentation Modal -->
<DocumentationModal
  show={showDocumentation}
  onClose={() => showDocumentation = false}
/>
