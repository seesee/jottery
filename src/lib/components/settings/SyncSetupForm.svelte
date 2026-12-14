<script lang="ts">
  import { _ } from 'svelte-i18n';
  import PasswordInput from '../PasswordInput.svelte';

  // Setup configuration
  export let syncEndpoint: string;
  export let deviceName: string;

  // Registration state
  export let registrationMode: 'select' | 'newUser' | 'existingUser';
  export let registrationStep: 'email' | 'pending' | 'device' | 'complete';
  export let userEmail: string;
  export let userPassword: string;
  export let userPasswordConfirm: string = '';
  export let notesPassword: string = '';
  export let registeringUser: boolean;
  export let registeringDevice: boolean;
  export let userRegistrationMessage: string;

  // Error handling
  export let syncError: string;

  // Callbacks
  export let onRegisterUser: () => void;
  export let onRegisterDevice: () => void;
  export let onResetRegistrationFlow: () => void;

  // The page is limited to the servers this vault already uses, so a new one
  // can only be reached after a reload
  export let serverNeedsReload: boolean = false;
  export let onReloadForServer: () => void = () => {};
</script>

<!-- Setup: Endpoint and Device Name -->
<div>
  <label for="sync-endpoint" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
    {$_('settings.syncSetup.endpoint.label')}
  </label>
  <input
    id="sync-endpoint"
    type="url"
    bind:value={syncEndpoint}
    placeholder={typeof window !== 'undefined' ? window.location.origin : 'https://example.com'}
    class="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
  />
  <p class="mt-1 text-xs text-gray-500 dark:text-gray-400">
    {$_('settings.syncSetup.endpoint.help')}
  </p>
  {#if serverNeedsReload}
    <div class="mt-2 bg-amber-50 dark:bg-amber-900/20 border border-amber-300 dark:border-amber-700 rounded-lg p-3" role="status">
      <p class="text-xs text-amber-900 dark:text-amber-100">
        {$_('settings.syncSetup.reloadNeeded.message')}
      </p>
      <button
        type="button"
        on:click={onReloadForServer}
        class="mt-2 px-3 py-1.5 bg-amber-600 hover:bg-amber-700 text-white text-xs font-medium rounded-md transition-colors"
        data-testid="btn-reload-for-server"
      >
        {$_('settings.syncSetup.reloadNeeded.button')}
      </button>
    </div>
  {/if}
</div>

<div>
  <label for="sync-device-name" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
    {$_('settings.syncSetup.deviceName.label')}
  </label>
  <input
    id="sync-device-name"
    type="text"
    bind:value={deviceName}
    placeholder={$_('settings.syncSetup.deviceName.placeholder')}
    class="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
  />
  <p class="mt-1 text-xs text-gray-500 dark:text-gray-400">
    {$_('settings.syncSetup.deviceName.help')}
  </p>
</div>

<!-- Device Sync Setup -->
{#if registrationMode === 'select'}
                <div class="space-y-3">
                  <div class="text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                    {$_('settings.syncSetup.chooseMethod')}
                  </div>

                  <!-- Option 1: Connect Existing Account -->
                  <div class="border-2 border-purple-500 dark:border-purple-600 rounded-lg p-4 bg-purple-50 dark:bg-purple-900/20">
                    <div class="flex items-start gap-3 mb-3">
                      <span class="text-2xl">🔗</span>
                      <div class="flex-1">
                        <div class="font-semibold text-purple-900 dark:text-purple-100 mb-1">
                          {$_('settings.syncSetup.existingAccount.title')}
                        </div>
                        <div class="text-xs text-purple-800 dark:text-purple-200 mb-2">
                          {@html $_('settings.syncSetup.existingAccount.subtitle')}
                        </div>
                        <div class="text-xs text-purple-700 dark:text-purple-300 space-y-1">
                          <div>{$_('settings.syncSetup.existingAccount.benefit1')}</div>
                          <div>{$_('settings.syncSetup.existingAccount.benefit2')}</div>
                          <div>{$_('settings.syncSetup.existingAccount.benefit3')}</div>
                        </div>
                      </div>
                    </div>
                    <button
                      on:click={() => registrationMode = 'existingUser'}
                      class="w-full px-4 py-2 bg-purple-600 hover:bg-purple-700 text-white text-sm font-medium rounded-md transition-colors"
                    >
                      {$_('settings.syncSetup.existingAccount.button')}
                    </button>
                  </div>

                  <!-- Option 2: Register with Server (First Device Only) -->
                  <div class="border-2 border-blue-500 dark:border-blue-600 rounded-lg p-4 bg-blue-50 dark:bg-blue-900/20">
                    <div class="flex items-start gap-3 mb-3">
                      <span class="text-2xl">🌐</span>
                      <div class="flex-1">
                        <div class="font-semibold text-blue-900 dark:text-blue-100 mb-1">
                          {$_('settings.syncSetup.registerServer.title')}
                        </div>
                        <div class="text-xs text-blue-800 dark:text-blue-200 mb-2">
                          {@html $_('settings.syncSetup.registerServer.subtitle')}
                        </div>
                        <div class="text-xs text-blue-700 dark:text-blue-300 space-y-1">
                          <div>{$_('settings.syncSetup.registerServer.benefit1')}</div>
                          <div>{$_('settings.syncSetup.registerServer.benefit2')}</div>
                          <div>{$_('settings.syncSetup.registerServer.benefit3')}</div>
                        </div>
                      </div>
                    </div>
                    <button
                      on:click={() => registrationMode = 'newUser'}
                      class="w-full px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white text-sm font-medium rounded-md transition-colors"
                    >
                      {$_('settings.syncSetup.registerServer.button')}
                    </button>
                  </div>

                  <!-- Info Box -->
                  <div class="bg-gray-100 dark:bg-gray-800 border border-gray-300 dark:border-gray-600 rounded-lg p-3">
                    <div class="text-xs text-gray-700 dark:text-gray-300 space-y-2">
                      <div>
                        {@html $_('settings.syncSetup.privacyNote')}
                      </div>
                      <div>
                        {@html $_('settings.syncSetup.selfHostNote')}
                      </div>
                    </div>
                  </div>
                </div>
{:else if registrationMode === 'newUser'}
                <div class="border border-blue-200 dark:border-blue-800 rounded-lg p-4 bg-blue-50 dark:bg-blue-900/20 space-y-3">
                  <div class="flex items-center justify-between mb-2">
                    <h4 class="font-medium text-sm text-gray-900 dark:text-white">
                      {$_('settings.syncSetup.registration.title')}
                    </h4>
                    <button
                      on:click={onResetRegistrationFlow}
                      class="text-xs text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white"
                    >
                      {$_('settings.syncSetup.back')}
                    </button>
                  </div>

                  {#if registrationStep === 'email'}
                    <div>
                      <label for="user-email" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                        {$_('settings.syncSetup.registration.emailLabel')}
                      </label>
                      <input
                        id="user-email"
                        type="email"
                        bind:value={userEmail}
                        placeholder={$_('settings.syncSetup.registration.emailPlaceholder')}
                        class="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
                      />
                    </div>
                    <div>
                      <label for="user-password" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                        {$_('settings.syncSetup.registration.passwordLabel')}
                      </label>
                      <PasswordInput
                        id="user-password"
                        bind:value={userPassword}
                        placeholder={$_('settings.syncSetup.registration.passwordPlaceholder')}
                        className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
                      />
                    </div>
                    <div>
                      <label for="user-password-confirm" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                        {$_('settings.syncSetup.registration.confirmPasswordLabel')}
                      </label>
                      <PasswordInput
                        id="user-password-confirm"
                        bind:value={userPasswordConfirm}
                        placeholder={$_('settings.syncSetup.registration.confirmPasswordPlaceholder')}
                        className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
                      />
                      <div class="mt-2 bg-amber-50 dark:bg-amber-900/20 border border-amber-300 dark:border-amber-700 rounded p-2">
                        <p class="text-xs text-amber-800 dark:text-amber-200 font-medium flex items-start gap-1">
                          <span>💡</span>
                          <span>{@html $_('settings.syncSetup.registration.passwordWarningTitle')}</span>
                        </p>
                        <p class="text-xs text-amber-700 dark:text-amber-300 mt-1 ml-5">
                          {$_('settings.syncSetup.registration.passwordWarningText')}
                        </p>
                      </div>
                    </div>
                    <div>
                      <label for="notes-password-new" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                        {$_('settings.syncSetup.notesPassword.label')}
                      </label>
                      <PasswordInput
                        id="notes-password-new"
                        bind:value={notesPassword}
                        placeholder={$_('settings.syncSetup.notesPassword.placeholder')}
                        className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
                      />
                      <p class="text-xs text-gray-600 dark:text-gray-400 mt-1">
                        {$_('settings.syncSetup.notesPassword.hintNew')}
                      </p>
                    </div>
                    <button
                      on:click={onRegisterUser}
                      disabled={!syncEndpoint || !userEmail || !userPassword || !userPasswordConfirm || !notesPassword || userPassword !== userPasswordConfirm || registeringUser || serverNeedsReload}
                      class="w-full px-4 py-2 bg-blue-600 hover:bg-blue-700 disabled:bg-blue-400 text-white text-sm font-medium rounded-md transition-colors"
                    >
                      {registeringUser ? $_('settings.syncSetup.registration.registering') : $_('settings.syncSetup.registration.registerButton')}
                    </button>
                    {#if userPasswordConfirm && userPassword !== userPasswordConfirm}
                      <p class="text-xs text-red-600 dark:text-red-400 mt-1">
                        {$_('settings.syncSetup.registration.passwordMismatch')}
                      </p>
                    {/if}
                  {:else if registrationStep === 'pending'}
                    <div class="bg-yellow-50 dark:bg-yellow-900/20 border border-yellow-200 dark:border-yellow-800 rounded p-3">
                      <div class="flex items-start gap-2">
                        <span class="text-xl">⏳</span>
                        <div>
                          <div class="font-semibold text-sm text-yellow-900 dark:text-yellow-100">
                            {$_('settings.syncSetup.registration.pendingTitle')}
                          </div>
                          <p class="text-xs text-yellow-800 dark:text-yellow-200 mt-1">
                            {userRegistrationMessage}
                          </p>
                          <p class="text-xs text-yellow-700 dark:text-yellow-300 mt-2">
                            {$_('settings.syncSetup.registration.pendingText')}
                          </p>
                          <p class="text-xs text-yellow-700 dark:text-yellow-300 mt-2">
                            <a
                              href="{syncEndpoint}/user"
                              target="_blank"
                              rel="noopener noreferrer"
                              class="underline hover:text-yellow-900 dark:hover:text-yellow-100"
                            >
                              {$_('settings.syncSetup.registration.checkStatusLink')}
                            </a>
                          </p>
                        </div>
                      </div>
                    </div>
                    <button
                      on:click={onRegisterDevice}
                      disabled={registeringDevice || serverNeedsReload}
                      class="w-full px-4 py-2 bg-green-600 hover:bg-green-700 disabled:bg-green-400 text-white text-sm font-medium rounded-md transition-colors"
                    >
                      {registeringDevice ? $_('settings.syncSetup.registration.completingSetup') : $_('settings.syncSetup.registration.approvedButton')}
                    </button>
                  {:else if registrationStep === 'device'}
                    <div class="bg-green-50 dark:bg-green-900/20 border border-green-200 dark:border-green-800 rounded p-3 mb-3">
                      <div class="text-xs text-green-800 dark:text-green-200">
                        {$_('settings.syncSetup.registration.deviceRegistering')}
                      </div>
                    </div>
                  {:else if registrationStep === 'complete'}
                    <div class="bg-green-50 dark:bg-green-900/20 border border-green-200 dark:border-green-800 rounded p-3">
                      <div class="flex items-start gap-2">
                        <span class="text-xl">✅</span>
                        <div>
                          <div class="font-semibold text-sm text-green-900 dark:text-green-100">
                            {$_('settings.syncSetup.registration.successTitle')}
                          </div>
                          <p class="text-xs text-green-800 dark:text-green-200 mt-2">
                            {@html $_('settings.syncSetup.registration.successText')}
                          </p>
                          <p class="text-xs text-green-700 dark:text-green-300 mt-2 font-medium">
                            {$_('settings.syncSetup.registration.successNextSteps')}
                          </p>
                        </div>
                      </div>
                    </div>
                    <button
                      on:click={onResetRegistrationFlow}
                      class="w-full px-4 py-2 bg-gray-600 hover:bg-gray-700 text-white text-sm font-medium rounded-md transition-colors mt-2"
                    >
                      {$_('settings.syncSetup.registration.done')}
                    </button>
                  {/if}
                </div>
{:else if registrationMode === 'existingUser'}
                <div class="border border-purple-200 dark:border-purple-800 rounded-lg p-4 bg-purple-50 dark:bg-purple-900/20 space-y-3">
                  <div class="flex items-center justify-between mb-2">
                    <h4 class="font-medium text-sm text-gray-900 dark:text-white">
                      {$_('settings.syncSetup.existingAccount.formTitle')}
                    </h4>
                    <button
                      on:click={onResetRegistrationFlow}
                      class="text-xs text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white"
                    >
                      {$_('settings.syncSetup.back')}
                    </button>
                  </div>

                  <div class="bg-purple-100 dark:bg-purple-900/30 border border-purple-200 dark:border-purple-700 rounded p-3 mb-3">
                    <p class="text-xs text-purple-800 dark:text-purple-200">
                      {$_('settings.syncSetup.existingAccount.infoText')}
                    </p>
                  </div>

                  <div>
                    <label for="existing-email" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                      {$_('settings.syncSetup.existingAccount.emailLabel')}
                    </label>
                    <input
                      id="existing-email"
                      type="email"
                      bind:value={userEmail}
                      placeholder={$_('settings.syncSetup.registration.emailPlaceholder')}
                      class="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-purple-500"
                    />
                  </div>
                  <div>
                    <label for="existing-password" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                      {$_('settings.syncSetup.existingAccount.passwordLabel')}
                    </label>
                    <PasswordInput
                      id="existing-password"
                      bind:value={userPassword}
                      placeholder={$_('settings.syncSetup.registration.passwordPlaceholder')}
                      className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-purple-500"
                    />
                  </div>
                  <div>
                    <label for="existing-notes-password" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">
                      {$_('settings.syncSetup.notesPassword.label')}
                    </label>
                    <PasswordInput
                      id="existing-notes-password"
                      bind:value={notesPassword}
                      placeholder={$_('settings.syncSetup.notesPassword.placeholder')}
                      className="w-full px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-purple-500"
                    />
                    <p class="text-xs text-gray-600 dark:text-gray-400 mt-1">
                      {$_('settings.syncSetup.notesPassword.hintExisting')}
                    </p>
                  </div>
                  <button
                    on:click={onRegisterDevice}
                    disabled={!syncEndpoint || !userEmail || !userPassword || !notesPassword || !deviceName || registeringDevice || serverNeedsReload}
                    class="w-full px-4 py-2 bg-purple-600 hover:bg-purple-700 disabled:bg-purple-400 text-white text-sm font-medium rounded-md transition-colors"
                  >
                    {registeringDevice ? $_('settings.syncSetup.existingAccount.connecting') : $_('settings.syncSetup.existingAccount.connectButton')}
                  </button>
                </div>
{/if}

<!-- Error Display -->
{#if syncError}
                <div class="bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-800 rounded-lg p-3">
                  <div class="flex items-start gap-2">
                    <span class="text-xl">⚠️</span>
                    <div>
                      <div class="font-semibold text-sm text-red-900 dark:text-red-100">
                        {$_('settings.syncSetup.error')}
                      </div>
                      <p class="text-xs text-red-800 dark:text-red-200 mt-1">
                        {syncError}
                      </p>
                    </div>
                  </div>
                </div>
              {/if}
