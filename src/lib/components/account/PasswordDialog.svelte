<script lang="ts">
  /**
   * The password of the account's key, which another device made. Where this device holds that key
   * too, there is a second way: to give the account this device's password.
   */
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { closeDialog, joiningNow, passwordWords, startJoin, type Said } from '../../services/accountScreens';
  import { accountNeed, joinView } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import { toast } from '../../utils/toast.svelte';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import ReadProgress from './ReadProgress.svelte';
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
  /** The password was right, and the rest needs nobody, so this can be hidden */
  $: running = isBusy && $joinView?.step === 'joining' ? $joinView : undefined;
  $: hasOwnKey = $accountNeed.kind === 'password' && $accountNeed.hasOwnKey;

  const close = () => closeDialog('password', 'samePassword');

  let isGone = false;
  onMount(() => {
    const going = joiningNow();
    if (going) follow(going);
    return () => { isGone = true; };
  });

  const start = () => follow(startJoin(password, usesOwn));

  /** Show what comes of it. Hidden, the card does that */
  async function follow(going: Promise<Said>) {
    isBusy = true;
    problem = stop = undefined;
    const said = await going;
    if (isGone) return;
    isBusy = false;
    if (said.isOver) {
      toast[said.tone]($_(said.text.key));
      close();
    } else if ('wrong' in said) {
      problem = said.wrong;
      password = '';
    } else {
      stop = said.stop;
    }
  }

  function switchWay() {
    usesOwn = !usesOwn;
    password = '';
    problem = stop = undefined;
  }
</script>

<AccountDialog title={$_(running ? 'accountSync.join.gettingTitle' : usesOwn ? 'accountSync.join.useOwn' : words?.title.key ?? 'accountSync.join.title')} onClose={close} isBusy={isBusy && !running}>
  {#if running}
    <ReadProgress label={$_('accountSync.join.gettingTitle')} progress={running.progress} />
    <p>{$_('accountSync.move.keepOpen')}</p>
  {:else}
  {#if usesOwn}
    <p>{$_('accountSync.join.useOwnHint')}</p>
  {:else if words}
    <!-- Right after the try, the field says it -->
    {#if problem !== words.body.key}<p>{$_(words.body.key, { values: words.body.values })}</p>{/if}
    <p class="text-sm">{$_('accountSync.join.newPassword')}</p>
  {/if}
  {#key usesOwn}
    <PasswordField label={$_(usesOwn ? 'accountSync.join.devicePassword' : 'accountSync.notesPassword')} bind:value={password} disabled={isBusy}
      onEnter={start} problem={problem && $_(problem)} />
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
  {/if}
  <svelte:fragment slot="buttons">
    {#if running}
      <DialogButton tone="main" onClick={close}>{$_('accountSync.move.background')}</DialogButton>
    {:else if usesOwn && !isIn}
      <DialogButton disabled={isBusy} onClick={switchWay}>{$_('common.back')}</DialogButton>
    {:else}
      <DialogButton disabled={isBusy} onClick={close}>{$_('accountSync.later')}</DialogButton>
    {/if}
    {#if !running}
      <DialogButton tone="main" disabled={!password || isBusy} onClick={start}>{$_(usesOwn ? 'accountSync.join.useOwn' : 'accountSync.carryOn')}</DialogButton>
    {/if}
  </svelte:fragment>
</AccountDialog>
