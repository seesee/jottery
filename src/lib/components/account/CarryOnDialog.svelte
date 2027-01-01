<script lang="ts">
  /** A move that was stopped: go on with it, or drop what was prepared */
  import { _ } from 'svelte-i18n';
  import { giveUp, startMove } from '../../services/accountMove';
  import { accountDialog, stopOf } from '../../services/accountScreens';
  import { accountNeed } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  const purpose = $accountNeed.kind === 'unfinished' ? $accountNeed.purpose : 'upgrade';
  let password = '';
  let isWrong = false;
  let stop: AnyStop | undefined;
  let isBusy = false;

  async function carryOn() {
    isBusy = true;
    isWrong = false;
    stop = undefined;
    try {
      if (await startMove(purpose, password)) accountDialog.set('move');
      else isWrong = true;
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }

  function drop() {
    accountDialog.set('move');
    giveUp();
  }
</script>

<AccountDialog title={$_(purpose === 'upgrade' ? 'accountSync.move.unfinishedUpgrade' : 'accountSync.move.unfinishedReplace')} onClose={() => accountDialog.set(null)} {isBusy}>
  <p>{$_('accountSync.move.unfinished')}</p>
  <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={carryOn}
    problem={isWrong ? $_('accountSync.join.wrongHere') : undefined} />
  {#if stop}<StopMessage reason={stop} />{/if}
  <p class="text-sm">{$_('accountSync.move.giveUpHint')}</p>
  <svelte:fragment slot="buttons">
    <DialogButton disabled={isBusy} onClick={() => accountDialog.set(null)}>{$_('accountSync.later')}</DialogButton>
    <DialogButton disabled={isBusy} onClick={drop}>{$_('accountSync.move.giveUp')}</DialogButton>
    <DialogButton tone="main" disabled={!password || isBusy} onClick={carryOn}>{$_('accountSync.carryOn')}</DialogButton>
  </svelte:fragment>
</AccountDialog>
