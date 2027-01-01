<script lang="ts">
  /** A new encryption key: what it does and doesn't do, the present password, and which one the new key gets */
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { verifyUnlockPassword } from '../../services/initService';
  import { noteService } from '../../services/noteService';
  import { replaceKeyWithNewPassword, startMove } from '../../services/accountMove';
  import { accountDialog, stopOf } from '../../services/accountScreens';
  import { devicesPage } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import { isNotesPasswordLongEnough } from '../../utils/passwordRules';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  let isChecked = false;
  let password = '';
  let choice: 'change' | 'keep' | undefined;
  let newPassword = '';
  let repeated = '';
  let problem: string | undefined;
  let failure: string | undefined;
  let stop: AnyStop | undefined;
  let isBusy = false;
  let count: number | undefined;
  let devicesUrl: string | undefined;
  // Each for itself: the link matters more than the number, which is left out if it can't be had
  onMount(async () => { devicesUrl = await devicesPage(); });
  onMount(async () => {
    try {
      count = (await noteService.getStats()).active;
    } catch (error) {
      console.error('[Account] Could not count the notes:', error);
    }
  });

  $: isShort = newPassword !== '' && !isNotesPasswordLongEnough(newPassword);
  $: differs = repeated !== '' && newPassword !== repeated;
  $: canStart = choice === 'keep' || (choice === 'change' && newPassword !== '' && !isShort && newPassword === repeated);

  async function check() {
    isBusy = true;
    problem = stop = undefined;
    try {
      isChecked = await verifyUnlockPassword(password);
      if (!isChecked) {
        problem = 'accountSync.join.wrongHere';
        password = '';
      }
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }

  async function start() {
    if (!canStart) return;
    isBusy = true;
    failure = undefined;
    try {
      if (choice === 'change') await replaceKeyWithNewPassword(password, newPassword);
      else if (!await startMove('replaceKey', password)) {
        // It was changed meanwhile
        isChecked = false;
        problem = 'accountSync.join.wrongHere';
        password = '';
        return;
      }
      accountDialog.set('move');
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
    } finally {
      isBusy = false;
    }
  }
</script>

<AccountDialog title={$_('accountSync.replace.title')} onClose={() => accountDialog.set(null)} step={isChecked} {isBusy}>
  {#if !isChecked}
    <p>{$_('accountSync.replace.what')}</p>
    <p>{$_('accountSync.replace.limits')}</p>
    <p>
      {$_('accountSync.replace.devices')}
      {#if devicesUrl}
        <a href={devicesUrl} target="_blank" rel="noopener noreferrer" class="underline hover:no-underline text-blue-700 dark:text-blue-300">{$_('accountSync.replace.openDevices')}</a>
      {/if}
    </p>
    {#if count !== undefined}<p class="text-sm">{$_('accountSync.replace.amount', { values: { count } })}</p>{/if}
    <PasswordField label={$_('accountSync.replace.current')} bind:value={password} disabled={isBusy} onEnter={check} problem={problem && $_(problem)} />
    {#if stop}<StopMessage reason={stop} />{/if}
  {:else}
    <!-- A fieldset is never narrower than its longest word unless it is told so -->
    <fieldset class="space-y-3 min-w-0" disabled={isBusy}>
      <legend class="font-medium mb-2">{$_('accountSync.replace.choose')}</legend>
      {#each [['change', 'changeHint'], ['keep', 'keepHint']] as [value, hint]}
        <label class="flex items-start gap-3 p-3 rounded-lg border cursor-pointer {choice === value ? 'border-blue-500 bg-blue-50 dark:bg-blue-900/20' : 'border-gray-300 dark:border-gray-600'}">
          <input type="radio" name="replace-key-password" {value} bind:group={choice} class="mt-1 h-4 w-4 accent-blue-600 flex-shrink-0" />
          <span class="min-w-0">
            <span class="block font-medium text-gray-900 dark:text-white">{$_(`accountSync.replace.${value}`)}</span>
            <span class="block text-sm">{$_(`accountSync.replace.${hint}`)}</span>
          </span>
        </label>
      {/each}
    </fieldset>
    {#if choice === 'change'}
      <PasswordField label={$_('settings.syncTab.changePassword.newPasswordLabel')} bind:value={newPassword} disabled={isBusy} autocomplete="new-password"
        problem={isShort ? $_('unlock.passwordMinLength') : undefined} />
      <PasswordField label={$_('settings.syncTab.changePassword.confirmPasswordLabel')} bind:value={repeated} disabled={isBusy} autocomplete="new-password" takesFocus={false}
        onEnter={start} problem={differs ? $_('settings.syncTab.changePassword.mismatch') : undefined} />
    {/if}
    {#if failure}<p class="text-sm text-red-700 dark:text-red-300" role="alert">{$_('settings.syncTab.changePassword.error', { values: { error: failure } })}</p>{/if}
  {/if}
  <svelte:fragment slot="buttons">
    <DialogButton disabled={isBusy} onClick={() => accountDialog.set(null)}>{$_('common.cancel')}</DialogButton>
    {#if isChecked}
      <DialogButton tone="main" disabled={!canStart || isBusy} onClick={start}>{$_('accountSync.replace.start')}</DialogButton>
    {:else}
      <DialogButton tone="main" disabled={!password || isBusy} onClick={check}>{$_('accountSync.replace.check')}</DialogButton>
    {/if}
  </svelte:fragment>
</AccountDialog>
