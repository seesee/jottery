<script lang="ts">
  /**
   * Change the vault password. Every vault has one, with or without sync, so
   * this sits in the General tab. With sync on, the server's copy of the
   * wrapped key is updated too.
   */
  import { _ } from 'svelte-i18n';
  import PasswordInput from '../PasswordInput.svelte';
  import { changePassword } from '../../services';
  import { isNotesPasswordLongEnough } from '../../utils/passwordRules';
  import { canReplaceKey, isPasswordOwed, passwordCase, showPassword } from '../../services/syncAccount';
  import { toast } from '../../utils/toast.svelte';

  // Password change state
  let showPasswordChange = false;
  let currentPasswordInput = '';
  let newPasswordInput = '';
  let confirmPasswordInput = '';
  let changingPassword = false;

  async function handleChangePassword() {
    if (!currentPasswordInput || !newPasswordInput) return;
    if (newPasswordInput !== confirmPasswordInput) return;
    if (!isNotesPasswordLongEnough(newPasswordInput)) return;

    changingPassword = true;
    // What fails once the new password opens the vault mustn't say that it failed: the old one is gone
    let isChanged = false;
    let serverKeyUpdated = false;
    try {
      try {
        ({ serverKeyUpdated } = await changePassword(currentPasswordInput, newPasswordInput, () => { isChanged = true; }));
        await showPassword();
      } catch (error) {
        if (!isChanged) throw error;
        console.error('[ChangePassword] The password has changed, but not all that follows from it:', error);
      }
      if (serverKeyUpdated) {
        toast.success($_('settings.syncTab.changePassword.success'));
      } else {
        toast.error($_('settings.syncTab.changePassword.serverKeyFailed'));
      }
      // Reset form
      currentPasswordInput = '';
      newPasswordInput = '';
      confirmPasswordInput = '';
      showPasswordChange = false;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      toast.error($_('settings.syncTab.changePassword.error', { values: { error: message } }));
    } finally {
      changingPassword = false;
    }
  }
</script>

<!-- Change Password -->
<div class="border border-gray-200 dark:border-gray-700 rounded-lg">
  <button
    type="button"
    on:click={() => showPasswordChange = !showPasswordChange}
    class="w-full flex items-center justify-between p-3 text-left"
  >
    <span class="text-sm font-medium text-gray-900 dark:text-white">
      {$_('settings.syncTab.changePassword.title')}
    </span>
    <span class="text-gray-500 dark:text-gray-400">
      {showPasswordChange ? '▼' : '▶'}
    </span>
  </button>

  {#if $isPasswordOwed}
    <p class="border-t border-gray-200 dark:border-gray-700 p-3 text-xs text-amber-800 dark:text-amber-200" data-testid="password-owed">{$_('accountSync.password.owed')}</p>
  {/if}

  {#if showPasswordChange}
    <div class="border-t border-gray-200 dark:border-gray-700 p-3 space-y-3">
      <p class="text-xs text-gray-600 dark:text-gray-400">
        {$_('settings.syncTab.changePassword.description')}
        {$_($canReplaceKey ? 'accountSync.password.limitsReplace' : 'accountSync.password.limits')}
      </p>
      {#if $passwordCase === 'changedElsewhere'}
        <p class="text-sm text-amber-800 dark:text-amber-200" data-testid="password-takes-over">{$_('accountSync.password.takesOver')}</p>
      {/if}

      <div>
        <label for="change-current-password" class="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
          {$_('settings.syncTab.changePassword.currentPasswordLabel')}
        </label>
        <PasswordInput
          id="change-current-password"
          bind:value={currentPasswordInput}
          placeholder={$_('settings.syncTab.changePassword.currentPasswordPlaceholder')}
          className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500 text-sm"
        />
      </div>

      <div>
        <label for="change-new-password" class="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
          {$_('settings.syncTab.changePassword.newPasswordLabel')}
        </label>
        <PasswordInput
          id="change-new-password"
          bind:value={newPasswordInput}
          placeholder={$_('settings.syncTab.changePassword.newPasswordPlaceholder')}
          className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500 text-sm"
        />
      </div>

      <div>
        <label for="change-confirm-password" class="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
          {$_('settings.syncTab.changePassword.confirmPasswordLabel')}
        </label>
        <PasswordInput
          id="change-confirm-password"
          bind:value={confirmPasswordInput}
          placeholder={$_('settings.syncTab.changePassword.confirmPasswordPlaceholder')}
          className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500 text-sm"
        />
        {#if confirmPasswordInput && newPasswordInput !== confirmPasswordInput}
          <p class="text-xs text-red-600 dark:text-red-400 mt-1">
            {$_('settings.syncTab.changePassword.mismatch')}
          </p>
        {/if}
        {#if newPasswordInput && !isNotesPasswordLongEnough(newPasswordInput)}
          <p class="text-xs text-red-600 dark:text-red-400 mt-1">
            {$_('unlock.passwordMinLength')}
          </p>
        {/if}
      </div>

      <button
        on:click={handleChangePassword}
        disabled={!currentPasswordInput || !newPasswordInput || !confirmPasswordInput || newPasswordInput !== confirmPasswordInput || !isNotesPasswordLongEnough(newPasswordInput) || changingPassword}
        class="w-full px-4 py-2 bg-blue-600 hover:bg-blue-700 disabled:bg-blue-400 text-white text-sm font-medium rounded-md transition-colors"
      >
        {changingPassword ? $_('settings.syncTab.changePassword.changing') : $_('settings.syncTab.changePassword.button')}
      </button>
    </div>
  {/if}
</div>
