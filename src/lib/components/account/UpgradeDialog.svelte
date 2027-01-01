<script lang="ts">
  /** The upgrade, before it begins. A device that never synced the account is warned first */
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { startMove } from '../../services/accountMove';
  import { accountDialog, act, begunWords, stopOf } from '../../services/accountScreens';
  import { accountNeed, countServerNotes } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  let isWarned = $accountNeed.kind === 'upgrade' && $accountNeed.neverSynced;
  let password = '';
  let isWrong = false;
  let stop: AnyStop | undefined;
  let isBusy = false;
  let count: number | undefined;
  onMount(async () => { count = await countServerNotes(); });

  async function later() {
    accountDialog.set(null);
    await act('later');
  }

  async function start() {
    isBusy = true;
    isWrong = false;
    stop = undefined;
    try {
      if (await startMove('upgrade', password)) accountDialog.set('move');
      else isWrong = true;
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }
</script>

<AccountDialog title={$_('accountSync.upgrade.title')} onClose={later} step={isWarned} {isBusy}>
  {#if isWarned}
    <p role="alert">{$_('accountSync.upgrade.neverSynced')}</p>
  {:else}
    {#each $accountNeed.kind === 'upgrade' ? begunWords($accountNeed) : [] as { key, values }}<p class="font-medium">{$_(key, { values })}</p>{/each}
    <p>{$_('accountSync.upgrade.body')}</p>
    <p>{$_('accountSync.upgrade.oldVersion')}</p>
    {#if count !== undefined}
      <p class="text-sm">{$_('accountSync.upgrade.amount', { values: { count } })}</p>
    {/if}
    <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={start}
      problem={isWrong ? $_('accountSync.join.wrongHere') : undefined} />
    {#if stop}<StopMessage reason={stop} />{/if}
  {/if}
  <svelte:fragment slot="buttons">
    {#if isWarned}
      <DialogButton onClick={() => { isWarned = false; }}>{$_('accountSync.upgrade.goAhead')}</DialogButton>
      <DialogButton tone="main" onClick={later}>{$_('accountSync.upgrade.stopHere')}</DialogButton>
    {:else}
      <DialogButton disabled={isBusy} onClick={later}>{$_('accountSync.later')}</DialogButton>
      <DialogButton tone="main" disabled={!password || isBusy} onClick={start}>{$_('accountSync.upgrade.start')}</DialogButton>
    {/if}
  </svelte:fragment>
</AccountDialog>
