<script lang="ts">
  /** The server's notes were deleted, and the person wants this device's there */
  import { _ } from 'svelte-i18n';
  import { accountDialog, act, closeDialog, sayOf, stopOf } from '../../services/accountScreens';
  import { accountNeed, uploadAgain } from '../../services/syncAccount';
  import type { AnyStop } from '../../services/syncTexts';
  import { toast } from '../../utils/toast.svelte';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import PasswordField from './PasswordField.svelte';
  import StopMessage from './StopMessage.svelte';

  let password = '';
  let problem: string | undefined;
  let stop: AnyStop | undefined;
  let isBusy = false;

  async function keepPaused() {
    accountDialog.set(null);
    await act('keepPaused');
  }

  async function upload() {
    isBusy = true;
    problem = stop = undefined;
    try {
      const result = await uploadAgain(password);
      // Another device was first, and made a key under another password
      if ($accountNeed.kind === 'password') return accountDialog.set('password');
      const said = sayOf(result, 'vault');
      if (said.isOver) {
        toast[said.tone]($_(said.text.key));
        closeDialog('upload');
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
</script>

<AccountDialog title={$_('accountSync.emptied.title')} onClose={() => accountDialog.set(null)} {isBusy}>
  <p>{$_('accountSync.emptied.password')}</p>
  <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={upload} problem={problem && $_(problem)} />
  {#if isBusy}<p class="text-sm" role="status">{$_('accountSync.emptied.working')}</p>{/if}
  {#if stop}<StopMessage reason={stop} />{/if}
  <svelte:fragment slot="buttons">
    <DialogButton disabled={isBusy} onClick={keepPaused}>{$_('accountSync.emptied.keepPaused')}</DialogButton>
    <DialogButton tone="main" disabled={!password || isBusy} onClick={upload}>{$_('accountSync.emptied.upload')}</DialogButton>
  </svelte:fragment>
</AccountDialog>
