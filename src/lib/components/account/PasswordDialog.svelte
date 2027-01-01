<script lang="ts">
  /**
   * The password of the account's key, which another device made. Where this device holds that key
   * too, there is a second way: to give the account this device's password.
   */
  import { _ } from 'svelte-i18n';
  import { closeDialog, passwordWords, sayOf, stopOf } from '../../services/accountScreens';
  import { accountNeed, joinAccount, useOwnPassword } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import { toast } from '../../utils/toast.svelte';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  /** Only to give the account this device's password, as it syncs already */
  export let isIn = false;

  // As it was when this opened: an answer changes what is needed while it is still being read
  const need = $accountNeed.kind === 'password' ? $accountNeed : undefined;
  const words = need && passwordWords(need);
  let usesOwn = isIn;
  let password = '';
  let problem: string | undefined;
  let stop: AnyStop | undefined = need?.trouble;
  let isBusy = false;
  $: hasOwnKey = $accountNeed.kind === 'password' && $accountNeed.hasOwnKey;

  const close = () => closeDialog('password', 'samePassword');

  async function carryOn() {
    isBusy = true;
    problem = stop = undefined;
    try {
      const said = sayOf(await joinAccount(password));
      if (said.isOver) {
        toast[said.tone]($_(said.text.key));
        close();
      } else if ('wrong' in said) {
        problem = said.wrong;
        password = '';
      } else {
        stop = said.stop;
      }
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }

  async function giveOwn() {
    isBusy = true;
    problem = stop = undefined;
    try {
      const answer = await useOwnPassword(password);
      if (answer === 'done') {
        toast.success($_('accountSync.password.fixed'));
        close();
      } else if (answer === 'wrongPassword') {
        problem = 'accountSync.join.wrongHere';
        password = '';
      } else {
        stop = answer.stopped;
      }
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }

  function switchWay() {
    usesOwn = !usesOwn;
    password = '';
    problem = stop = undefined;
  }
</script>

<AccountDialog title={usesOwn ? $_('accountSync.join.useOwn') : $_(words?.title.key ?? 'accountSync.join.title')} onClose={close} {isBusy}>
  {#if usesOwn}
    <p>{$_('accountSync.join.useOwnHint')}</p>
  {:else if words}
    <p>{$_(words.body.key, { values: words.body.values })}</p>
    <p class="text-sm">{$_('accountSync.join.newPassword')}</p>
  {/if}
  {#key usesOwn}
    <PasswordField label={$_(usesOwn ? 'accountSync.join.devicePassword' : 'accountSync.notesPassword')} bind:value={password} disabled={isBusy}
      onEnter={usesOwn ? giveOwn : carryOn} problem={problem && $_(problem)} />
  {/key}
  {#if isBusy}<p class="text-sm" role="status">{$_(isIn ? 'accountSync.join.givingOwn' : 'accountSync.join.working')}</p>{/if}
  {#if stop}<StopMessage reason={stop} />{/if}
  {#if hasOwnKey && !usesOwn}
    <div class="border-t border-gray-200 dark:border-gray-700 pt-4 text-sm space-y-2">
      <p class="font-medium">{$_('accountSync.join.unknown')}</p>
      <p>{$_('accountSync.join.useOwnHint')}</p>
      <DialogButton disabled={isBusy} onClick={switchWay}>{$_('accountSync.join.useOwn')}</DialogButton>
    </div>
  {/if}
  <svelte:fragment slot="buttons">
    {#if usesOwn && !isIn}
      <DialogButton disabled={isBusy} onClick={switchWay}>{$_('common.back')}</DialogButton>
    {:else}
      <DialogButton disabled={isBusy} onClick={close}>{$_('accountSync.later')}</DialogButton>
    {/if}
    <DialogButton tone="main" disabled={!password || isBusy} onClick={usesOwn ? giveOwn : carryOn}>
      {$_(usesOwn ? 'accountSync.join.useOwn' : 'accountSync.carryOn')}
    </DialogButton>
  </svelte:fragment>
</AccountDialog>
