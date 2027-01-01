<script lang="ts">
  /** A move that was stopped: go on with it, or drop what was prepared */
  import { _ } from 'svelte-i18n';
  import { carryOnMove, giveUp } from '../../services/accountMove';
  import { accountDialog, showMove, stopOf, unfinishedWords } from '../../services/accountScreens';
  import { accountNeed } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  // As it was when this opened, as it is over once something is done about it
  const need = $accountNeed.kind === 'unfinished' ? $accountNeed : { purpose: 'upgrade' as const };
  const mayBeDone = 'mayBeDone' in need && !!need.mayBeDone;
  const { title, body } = unfinishedWords(need);
  let password = '';
  let isWrong = false;
  let stop: AnyStop | undefined;
  let isBusy = false;

  async function carryOn() {
    isBusy = true;
    isWrong = false;
    stop = undefined;
    try {
      if (await carryOnMove(password)) showMove();
      else isWrong = true;
    } catch (error) {
      stop = stopOf(error);
    } finally {
      isBusy = false;
    }
  }

  async function drop() {
    accountDialog.set('move');
    await giveUp();
    showMove();
  }
</script>

<AccountDialog title={$_(title.key)} onClose={() => accountDialog.set(null)} {isBusy}>
  <p>{$_(body.key)}</p>
  <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={carryOn}
    problem={isWrong ? $_('accountSync.join.wrongHere') : undefined} />
  {#if stop}<StopMessage reason={stop} />{/if}
  {#if !mayBeDone}<p class="text-sm">{$_('accountSync.move.giveUpHint')}</p>{/if}
  <svelte:fragment slot="buttons">
    <DialogButton disabled={isBusy} onClick={() => accountDialog.set(null)}>{$_('accountSync.later')}</DialogButton>
    <DialogButton disabled={isBusy} onClick={drop}>{$_('accountSync.move.giveUp')}</DialogButton>
    <DialogButton tone="main" disabled={!password || isBusy} onClick={carryOn}>{$_('accountSync.carryOn')}</DialogButton>
  </svelte:fragment>
</AccountDialog>
