<script lang="ts">
  import { auth } from '../lib/auth.svelte';
  import { ApiError } from '../lib/api';
  import { describeError } from '../lib/apiErrors';
  import { _ } from 'svelte-i18n';

  let email = $state('');
  let password = $state('');
  let error = $state<string | null>(null);
  let loading = $state(false);

  function describeRefusal(err: unknown): string {
    if (err instanceof ApiError && err.status === 401) {
      return $_('login.errors.invalidCredentials');
    }
    if (err instanceof ApiError && err.status === 403) {
      // The server says which rule refused the sign-in. A 403 with no text comes
      // from in front of the server, such as the proxy's list of allowed addresses.
      if (err.message === 'Admin access required') {
        return $_('login.errors.adminRequired');
      }
      if (err.message === 'Account pending admin approval') {
        return $_('userPortal.login.errors.accountPending');
      }
      if (err.message === 'Account deactivated') {
        return $_('userPortal.login.errors.accountInactive');
      }
      return $_('errors.forbidden');
    }
    return describeError(err, $_, 'login.errors.unexpected');
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    error = null;
    loading = true;

    try {
      await auth.login(email, password);
      // Navigation will be handled by App.svelte watching auth state
    } catch (err) {
      error = describeRefusal(err);
    } finally {
      loading = false;
    }
  }
</script>

<div class="min-h-screen flex items-center justify-center bg-gray-100">
  <div class="max-w-md w-full bg-white rounded-lg shadow-lg p-8">
    <div class="text-center mb-8">
      <h1 class="text-3xl font-bold text-gray-900">{$_('login.title')}</h1>
      <p class="text-gray-600 mt-2">{$_('login.subtitle')}</p>
    </div>

    <form onsubmit={handleSubmit} class="space-y-6">
      {#if auth.sessionExpired && !error}
        <div role="status" class="bg-amber-50 border border-amber-200 text-amber-800 px-4 py-3 rounded">
          {$_('session.expired')}
        </div>
      {/if}

      {#if error}
        <div role="alert" class="bg-red-50 border border-red-200 text-red-700 px-4 py-3 rounded">
          {error}
        </div>
      {/if}

      <div>
        <label for="email" class="block text-sm font-medium text-gray-700 mb-2">
          {$_('login.email')}
        </label>
        <input
          id="email"
          type="email"
          autocomplete="username"
          required
          bind:value={email}
          disabled={loading}
          class="w-full px-3 py-2 border border-gray-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-500 disabled:bg-gray-100"
          placeholder={$_('login.placeholder.email')}
        />
      </div>

      <div>
        <label for="password" class="block text-sm font-medium text-gray-700 mb-2">
          {$_('login.password')}
        </label>
        <input
          id="password"
          type="password"
          autocomplete="current-password"
          required
          bind:value={password}
          disabled={loading}
          class="w-full px-3 py-2 border border-gray-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-500 disabled:bg-gray-100"
          placeholder={$_('login.placeholder.password')}
        />
      </div>

      <button
        type="submit"
        disabled={loading}
        class="w-full bg-blue-600 text-white py-2 px-4 rounded-md hover:bg-blue-700 focus:outline-none focus:ring-2 focus:ring-blue-500 focus:ring-offset-2 disabled:bg-gray-400 disabled:cursor-not-allowed transition-colors"
      >
        {loading ? $_('login.signingIn') : $_('login.signIn')}
      </button>
    </form>
  </div>
</div>
