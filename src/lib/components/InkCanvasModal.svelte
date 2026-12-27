<script lang="ts">
  import { onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import type { Drawing } from '../../../ink/src';
  import { modal } from '../actions';
  import { lockApplication } from '../services/lockService';
  import { settings } from '../stores/appStore';
  import type { CancelQuestion } from '../utils/drawingFlow';
  import { matchesShortcut } from '../utils/keyboardShortcuts';
  import ConfirmModal from './ConfirmModal.svelte';
  import InkCanvasHost from './InkCanvasHost.svelte';

  /** As loaded. Only a drawing that was loaded can be opened, so none is saved over unseen. */
  export let drawing: Drawing;
  /** Rejects if the drawing couldn't be saved */
  export let onSave: (drawing: Drawing) => Promise<void>;
  export let onClose: () => void;
  /** Whether the note doesn't have it yet. It then isn't saved while there is nothing on it. */
  export let isNew: boolean = false;
  /** Why it couldn't be saved where it was drawn, if that is why it is shown here */
  export let failure: unknown = undefined;
  export let forceMobileLayout: boolean = false;

  let dialog: HTMLDivElement;
  let canvas: InkCanvasHost | undefined;
  let isSaving = false;
  let question: CancelQuestion | null = null;

  /**
   * Save now, without closing: the app is about to lock or be hidden. If this rejects, the
   * canvas says why.
   */
  export async function saveNow(): Promise<void> {
    await canvas?.saveNow();
  }

  async function handleDone() {
    if (isSaving) return;
    isSaving = true;
    // The controls can't have the focus meanwhile, and keys should still come here
    dialog.focus();
    try {
      await saveNow();
      onClose();
    } catch {
      // It has been said, and the drawing is still there
    } finally {
      isSaving = false;
    }
  }

  function handleCancel() {
    if (isSaving) return;
    question = canvas?.cancelQuestion() ?? null;
    if (!question) onClose();
  }

  /** Leave everything as it was before the canvas opened */
  async function handleDiscard() {
    const isSaved = question !== 'discard';
    question = null;
    if (!isSaved) {
      canvas?.discard();
      onClose();
      return;
    }

    isSaving = true;
    dialog.focus();
    try {
      await canvas?.revert();
      onClose();
    } catch {
      // The canvas has said so
    } finally {
      isSaving = false;
    }
  }

  /** Go on drawing, or if the note has it already, leave it there with all that was drawn */
  function handleKeep() {
    const isSaved = question !== 'discard';
    question = null;
    if (isSaved) void handleDone();
  }

  function handleKeydown(event: KeyboardEvent) {
    if (!isSaving && !question) canvas?.handleKey(event);
  }

  /**
   * The app's shortcuts are heard on the window, and would act on the note beneath: this
   * is where every key stops, wherever the focus is. Only locking still works.
   */
  function handleDocumentKeydown(event: KeyboardEvent) {
    const isOutside = !(event.target as Element | null)?.closest?.('[role="dialog"]');
    if (matchesShortcut(event, $settings.keyboardShortcuts?.lockApp)) {
      event.preventDefault();
      void lockApplication();
    } else if (isOutside) {
      handleKeydown(event);
    }
    event.stopPropagation();
  }

  onMount(() => {
    document.addEventListener('keydown', handleDocumentKeydown);
    return () => document.removeEventListener('keydown', handleDocumentKeydown);
  });
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  bind:this={dialog}
  class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 focus:outline-none {forceMobileLayout ? '' : 'p-4'}"
  role="dialog"
  aria-modal="true"
  aria-label={$_(isNew ? 'ink.insert' : 'ink.edit')}
  aria-busy={isSaving}
  tabindex="-1"
  data-testid="ink-modal"
  on:keydown={handleKeydown}
  use:modal
>
  <div
    class="ink-theme-by-class relative flex h-full w-full flex-col bg-white dark:bg-gray-800 {forceMobileLayout
      ? ''
      : 'max-w-6xl rounded-lg shadow-xl'}"
  >
    <InkCanvasHost
      bind:this={canvas}
      {drawing}
      {onSave}
      {isNew}
      {failure}
      {isSaving}
      isRounded={!forceMobileLayout}
      onDone={handleDone}
      onCancel={handleCancel}
    />

    {#if isSaving}
      <div class="absolute inset-0 z-20 flex items-center justify-center bg-black/20" role="status">
        <div class="flex items-center gap-3 rounded-lg bg-white px-4 py-3 text-gray-900 shadow-xl dark:bg-gray-800 dark:text-gray-100">
          <svg class="h-5 w-5 animate-spin text-blue-600 dark:text-blue-400" fill="none" viewBox="0 0 24 24" aria-hidden="true">
            <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
            <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4z"></path>
          </svg>
          {$_('ink.saving')}
        </div>
      </div>
    {/if}
  </div>
</div>

<!-- After the canvas, so it sits on top -->
<ConfirmModal
  show={question !== null}
  title={$_(`ink.${question ?? 'discard'}Title`)}
  message={$_(`ink.${question ?? 'discard'}Message`)}
  confirmText={$_(`ink.${question ?? 'discard'}Confirm`)}
  cancelText={$_(question === 'discard' ? 'ink.keepDrawing' : 'ink.keepSaved')}
  onConfirm={handleDiscard}
  onCancel={handleKeep}
/>
