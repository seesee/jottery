<script lang="ts">
  /**
   * An upgrade or a new key under way: how far it is, what it asks for, and how it ended. It runs
   * without this dialogue, so that closing it stops nothing.
   */
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { agreeToLeave, answerPassword, dismissMove, moveView, startMove, stopMove, type MoveView } from '../../services/accountMove';
  import { accountDialog, closeDialog, dialogFor, moveTitle, quarterOf, stopOf } from '../../services/accountScreens';
  import { accountNeed, devicesPage } from '../../services/syncAccount';
  import { stopText, type AnyStop } from '../../services/syncTexts';
  import { attachmentService } from '../../services/attachmentService';
  import { formatDate } from '../../utils/dateFormat';
  import AccountDialog from './AccountDialog.svelte';
  import DialogButton from './DialogButton.svelte';
  import LeftList from './LeftList.svelte';
  import PasswordField from './PasswordField.svelte';
  import ShownDate from './ShownDate.svelte';
  import StopMessage from './StopMessage.svelte';

  let password = '';
  let isWrongHere = false;
  let problem: AnyStop | undefined;
  let isBusy = false;
  let keepsCopies = true;
  let devicesUrl: string | undefined;
  onMount(async () => {
    devicesUrl = await devicesPage();
  });

  $: view = $moveView;
  $: quarter = quarterOf(view);
  $: next = dialogFor($accountNeed);
  $: copies = view?.step === 'agree' ? view.items.filter(({ canCopy, copiedTo }) => canCopy || copiedTo).length : 0;
  $: staysBehind = view?.step === 'agree' ? view.items.length - (keepsCopies ? copies : 0) : 0;
  // What was typed for one step isn't for the next
  $: step = view?.step;
  $: forgetTyped(step);
  function forgetTyped(_step: unknown) { password = ''; isWrongHere = false; problem = undefined; }

  const TITLES = { password: 'move.passwordTitle', agree: 'left.title', elsewhere: 'elsewhere.title', lost: 'elsewhere.lostTitle' } as const;
  function titleOf(now: NonNullable<typeof view>): string {
    switch (now.step) {
      case 'running':
      case 'gaveUp': return moveTitle(now.purpose);
      case 'givingUp': return 'accountSync.move.giveUpTitle';
      case 'done': return `accountSync.move.${now.purpose === 'upgrade' ? 'upgradeDone' : 'replaceDone'}`;
      case 'stopped': return stopText(now.reason).title;
      default: return `accountSync.${TITLES[now.step]}`;
    }
  }

  $: waitText = ({ seconds }: { seconds?: number }) => seconds === undefined ? $_('accountSync.move.retrying') : $_('accountSync.move.waiting', { values: { seconds } });
  /** What became of it, where that is known */
  const knownOf = ({ isDone, mayBeDone, wasGivingUp, isKept }: Extract<MoveView, { step: 'stopped' }>): string | undefined =>
    isDone ? 'accountSync.move.switched' : mayBeDone ? 'accountSync.move.mayBeDone' : wasGivingUp ? 'accountSync.move.notGivenUp' : isKept ? 'accountSync.move.stopped' : undefined;

  const hide = () => closeDialog('move');
  /** The end was seen */
  function close() {
    hide();
    dismissMove();
  }
  function goOn() {
    dismissMove();
    accountDialog.set(next ?? null);
  }
  $: isEnd = step === 'elsewhere' || step === 'lost' || step === 'stopped' || step === 'gaveUp' || step === 'done';

  /** @param isTaken - False if it isn't the password that it has to be */
  async function give(isTaken: () => Promise<boolean>) {
    isBusy = true;
    isWrongHere = false;
    problem = undefined;
    try {
      isWrongHere = !await isTaken();
      password = '';
    } catch (error) {
      problem = stopOf(error);
    } finally {
      isBusy = false;
    }
  }
  const answer = () => give(() => answerPassword(password));
  const takeOver = () => give(async () => !view || startMove(view.purpose, password, { takeOver: true }));
</script>

{#if view}
  <AccountDialog title={$_(titleOf(view))} onClose={isEnd ? close : hide} {isBusy}>
    {#if view.step === 'running'}
      {@const { progress, waiting } = view}
      <div
        role="progressbar" aria-label={$_(titleOf(view))} aria-valuemin="0" aria-valuemax="100"
        aria-valuenow={progress?.of ? Math.min(100, Math.round(100 * progress.read / progress.of)) : undefined}
        class="h-2 rounded-full bg-gray-200 dark:bg-gray-700 overflow-hidden"
      >
        <div class="h-full bg-blue-600 dark:bg-blue-400 transition-all {progress?.of ? '' : 'animate-pulse'}" style="width: {progress?.of ? Math.min(100, 100 * progress.read / progress.of) : 100}%"></div>
      </div>
      <ul class="text-sm flex flex-wrap gap-x-4 gap-y-1 tabular-nums" data-testid="move-progress">
        {#if !progress}
          <li>{$_('accountSync.move.starting')}</li>
        {:else}
          <li>{progress.of ? $_('accountSync.move.readOf', { values: { read: Math.min(progress.read, progress.of), of: progress.of } }) : $_('accountSync.move.read', { values: { read: progress.read } })}</li>
          <li>{$_('accountSync.move.sent', { values: { sent: progress.sent } })}</li>
          <li>{$_('accountSync.move.files', { values: { files: progress.files } })}</li>
        {/if}
      </ul>
      <p class="sr-only" role="status">{quarter === undefined ? '' : $_('accountSync.move.progress', { values: { percent: quarter } })}</p>
      {#if waiting}<p class="text-sm" role="status">{waitText(waiting)}</p>{/if}
      <p>{$_('accountSync.move.keepOpen')}</p>
      <p class="text-sm">{$_('accountSync.move.stopHint')}</p>

    {:else if view.step === 'givingUp'}
      <p>{$_('accountSync.move.givingUp')}</p>
      {#if view.waiting}<p class="text-sm" role="status">{waitText(view.waiting)}</p>{/if}

    {:else if view.step === 'password'}
      <p>{$_(view.whose === 'vault' ? 'accountSync.move.vaultPassword' : 'accountSync.move.accountPassword')}</p>
      <PasswordField label={$_('accountSync.notesPassword')} bind:value={password} disabled={isBusy} onEnter={answer}
        problem={isWrongHere || (view.wasWrong && view.whose === 'vault') ? $_('accountSync.join.wrongHere') : view.wasWrong ? $_('accountSync.join.wrong') : undefined} />

    {:else if view.step === 'agree'}
      <p>{$_('accountSync.left.intro', { values: { count: view.items.length } })}</p>
      {#if view.fresh}<p role="status">{$_('accountSync.left.grown')}</p>{/if}
      <LeftList items={view.items} purpose={view.purpose} fresh={view.fresh} />
      {#if copies > 0}
        <label class="flex items-start gap-3 text-sm">
          <input type="checkbox" bind:checked={keepsCopies} class="mt-0.5 h-4 w-4 accent-blue-600 flex-shrink-0" />
          <span><span class="font-medium">{$_('accountSync.left.keepCopies')}</span> ({copies})</span>
        </label>
      {/if}

    {:else if view.step === 'elsewhere'}
      <p>{view.device ? $_('accountSync.elsewhere.body', { values: { device: view.device } }) : $_('accountSync.elsewhere.unnamed')}</p>
      {#if view.lastActivity && !Number.isNaN(Date.parse(view.lastActivity))}
        {@const [before, after] = $_('accountSync.elsewhere.lastSeen', { values: { time: '\n' } }).split('\n')}
        <p class="text-sm">{before}<ShownDate date={formatDate(view.lastActivity, { dateStyle: 'medium', timeStyle: 'short' })} />{after}</p>
      {/if}
      {#if view.canTakeOver}
        <p>{$_('accountSync.elsewhere.takeOverHint')}</p>
        <PasswordField label={$_('accountSync.elsewhere.password')} bind:value={password} disabled={isBusy} onEnter={takeOver} takesFocus={false}
          problem={isWrongHere ? $_('accountSync.join.wrongHere') : undefined} />
      {:else}
        <p>{$_('accountSync.elsewhere.wait')}</p>
      {/if}

    {:else if view.step === 'lost'}
      <p>{$_('accountSync.elsewhere.lost', { values: { device: view.device ?? $_('accountSync.elsewhere.anotherDevice') } })}</p>

    {:else if view.step === 'stopped'}
      <StopMessage reason={view.reason} isTitled={false} />
      {@const known = knownOf(view)}
      {#if known}<p>{$_(known)}</p>{/if}
      {#if view.copyBytes !== undefined}
        <p class="text-sm">{$_('accountSync.move.roomUsed', { values: { size: attachmentService.formatFileSize(view.copyBytes) } })}</p>
      {/if}

    {:else if view.step === 'gaveUp'}
      <p>{$_('accountSync.move.gaveUp')}</p>

    {:else if view.step === 'done'}
      <p>{$_(view.purpose === 'upgrade' ? 'accountSync.move.upgradeDoneBody' : 'accountSync.move.replaceDoneBody')}</p>
      {#if view.purpose === 'replaceKey' && devicesUrl}
        <p><a href={devicesUrl} target="_blank" rel="noopener noreferrer" class="underline hover:no-underline text-blue-700 dark:text-blue-300">{$_('accountSync.replace.openDevices')}</a></p>
      {/if}
      {#if view.passwordDiffers}<p>{$_('accountSync.join.doneDiffers')}</p>{/if}
      {#if view.leftBehind > 0}<p class="text-sm">{$_('accountSync.move.leftBehind', { values: { count: view.leftBehind } })}</p>{/if}
      {#if view.mayHoldOldCopies}<p class="text-sm">{$_('accountSync.move.oldCopies')}</p>{/if}
    {/if}

    {#if view.passwordChanged}<p class="font-medium">{$_('accountSync.move.passwordChanged')}</p>{/if}
    {#if problem}<StopMessage reason={problem} />{/if}

    <svelte:fragment slot="buttons">
      {#if view.step === 'running' || view.step === 'givingUp'}
        <DialogButton disabled={view.isStopping} onClick={stopMove}>{$_(view.isStopping ? 'accountSync.move.stopping' : 'accountSync.move.stop')}</DialogButton>
        <DialogButton tone="main" onClick={hide}>{$_('accountSync.move.background')}</DialogButton>
      {:else if view.step === 'password'}
        <DialogButton disabled={isBusy} onClick={stopMove}>{$_('accountSync.left.notNow')}</DialogButton>
        <DialogButton tone="main" disabled={!password || isBusy} onClick={answer}>{$_('accountSync.carryOn')}</DialogButton>
      {:else if view.step === 'agree'}
        <DialogButton onClick={stopMove}>{$_('accountSync.left.notNow')}</DialogButton>
        <DialogButton tone="main" onClick={() => agreeToLeave({ copyNotes: keepsCopies && copies > 0 })}>
          {$_(keepsCopies && copies > 0 ? 'accountSync.left.agreeCopies' : 'accountSync.left.agree', { values: { count: staysBehind } })}
        </DialogButton>
      {:else}
        <DialogButton tone={view.step === 'done' || view.step === 'gaveUp' || view.step === 'lost' ? 'main' : 'plain'} disabled={isBusy} onClick={close}>{$_('accountSync.close')}</DialogButton>
        {#if view.step === 'elsewhere' && view.canTakeOver}
          <DialogButton tone="main" disabled={!password || isBusy} onClick={takeOver}>{$_('accountSync.elsewhere.takeOver')}</DialogButton>
        {:else if view.step === 'stopped' && next}
          <DialogButton tone="main" onClick={goOn}>{$_('accountSync.carryOn')}</DialogButton>
        {/if}
      {/if}
    </svelte:fragment>
  </AccountDialog>
{/if}
