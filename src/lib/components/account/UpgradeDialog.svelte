<script lang="ts">
  /** The upgrade, before it begins. A device that never synced the account is warned first */
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { startMove } from '../../services/accountMove';
  import { accountDialog, act } from '../../services/accountScreens';
  import { accountNeed, countServerNotes } from '../../services/syncAccount';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';

  let isWarned = $accountNeed.kind === 'upgrade' && $accountNeed.neverSynced;
  let password = '';
  let isWrong = false;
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
    try {
      if (await startMove('upgrade', password)) accountDialog.set('move');
      else isWrong = true;
    } finally {
      isBusy = false;
    }
  }
</script>

<AccountDialog title={$_('accountSync.upgrade.title')} onClose={later} step={isWarned}>
  {#if isWarned}
    <p role="alert">{$_('accountSync.upgrade.neverSynced')}</p>
  {:else}
    <p>{$_('accountSync.upgrade.body')}</p>
    <p>{$_('accountSync.upgrade.oldVersion')}</p>
    {#if count !== undefined}
      <p class="text-sm">{$_('accountSync.upgrade.amount', { values: { count } })}</p>
    {/if}
    <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={start}
      problem={isWrong ? $_('accountSync.join.wrongHere') : undefined} />
  {/if}
  <svelte:fragment slot="buttons">
    {#if isWarned}
      <DialogButton onClick={() => { isWarned = false; }}>{$_('accountSync.upgrade.goAhead')}</DialogButton>
      <DialogButton tone="main" onClick={later}>{$_('accountSync.upgrade.stopHere')}</DialogButton>
    {:else}
      <DialogButton onClick={later}>{$_('accountSync.later')}</DialogButton>
      <DialogButton tone="main" disabled={!password || isBusy} onClick={start}>{$_('accountSync.upgrade.start')}</DialogButton>
    {/if}
  </svelte:fragment>
</AccountDialog>
