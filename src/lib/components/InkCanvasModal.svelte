<script lang="ts">
  import { onMount } from 'svelte';
  import { _, locale } from 'svelte-i18n';
  import type { Drawing } from '../../../ink/src';
  import { browserClock, handleInkKey, mountSurface, mountToolbar } from '../../../ink/src/ui';
  import type { Surface, Toolbar, ToolbarLabels } from '../../../ink/src/ui';
  import '../../../ink/src/ui/ink.css';
  import { modal } from '../actions';
  import { lockApplication } from '../services/lockService';
  import { settings } from '../stores/appStore';
  import { createDrawingSaver, drawingErrorKey } from '../utils/drawingFlow';
  import type { CancelQuestion, DrawingSaver } from '../utils/drawingFlow';
  import { matchesShortcut } from '../utils/keyboardShortcuts';
  import { tellOnceUnlocked } from '../utils/pendingSave';
  import { translate } from '../utils/translate';
  import ConfirmModal from './ConfirmModal.svelte';

  /** As loaded. Only a drawing that was loaded can be opened, so none is saved over unseen. */
  export let drawing: Drawing;
  /** Rejects if the drawing couldn't be saved */
  export let onSave: (drawing: Drawing) => Promise<void>;
  export let onClose: () => void;
  /** Whether the note doesn't have it yet. It then isn't saved while there is nothing on it. */
  export let isNew: boolean = false;
  export let forceMobileLayout: boolean = false;

  const TEXT_LABELS = [
    'pen', 'pencil', 'shade', 'eraser', 'areaEraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse', 'shapes',
    'colour', 'customColour', 'width', 'opacity', 'paper', 'plain', 'ruled', 'grid', 'dots', 'undo', 'redo',
    'fingerDraws', 'fit', 'zoomIn', 'zoomOut', 'duplicate', 'deleteSelection', 'done', 'cancel', 'drawingFull',
    'pageEdge', 'style', 'more',
  ] as const satisfies readonly (keyof ToolbarLabels)[];
  /** In the order of the palette */
  const COLOURS = ['black', 'grey', 'red', 'orange', 'yellow', 'green', 'blue', 'purple'];

  let dialog: HTMLDivElement;
  let toolbarHost: HTMLDivElement;
  let surfaceHost: HTMLDivElement;
  let surface: Surface | undefined;
  let toolbar: Toolbar | undefined;
  let saver: DrawingSaver | undefined;

  let isSaving = false;
  let question: CancelQuestion | null = null;
  let isDiscarded = false;
  let error: string | null = null;

  function labels(): ToolbarLabels {
    const texts = Object.fromEntries(TEXT_LABELS.map(key => [key, $_(`ink.${key}`)]));
    return {
      ...(texts as Record<(typeof TEXT_LABELS)[number], string>),
      colourNames: COLOURS.map(name => $_(`ink.colourNames.${name}`)),
    };
  }

  function formatNumber(value: number, kind: 'width' | 'percent'): string {
    const language = $locale ?? undefined;
    return kind === 'percent'
      ? new Intl.NumberFormat(language, { style: 'percent' }).format(value / 100)
      : new Intl.NumberFormat(language, { maximumFractionDigits: 1 }).format(value);
  }

  /**
   * Save now, without closing: the app is about to lock or be hidden. If this rejects, the
   * canvas says why.
   */
  export async function saveNow(): Promise<void> {
    if (isDiscarded) return;
    try {
      await saver?.save();
      error = null;
    } catch (reason) {
      console.error('[InkCanvasModal] Failed to save the drawing:', reason);
      error = $_(drawingErrorKey(reason));
      throw reason;
    } finally {
      guardLeaving();
    }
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
    question = saver?.cancelQuestion() ?? null;
    if (!question) onClose();
  }

  /** Leave everything as it was before the canvas opened */
  async function handleDiscard() {
    const isSaved = question !== 'discard';
    question = null;
    if (!isSaved) {
      isDiscarded = true;
      onClose();
      return;
    }

    isSaving = true;
    dialog.focus();
    try {
      await saver?.revert();
      onClose();
    } catch (reason) {
      console.error('[InkCanvasModal] Failed to take the drawing back:', reason);
      error = $_('ink.revertFailed');
    } finally {
      isSaving = false;
      guardLeaving();
    }
  }

  /** Go on drawing, or if the note has it already, leave it there with all that was drawn */
  function handleKeep() {
    const isSaved = question !== 'discard';
    question = null;
    if (isSaved) void handleDone();
  }

  function handleKeydown(event: KeyboardEvent) {
    if (surface && toolbar && !isSaving && !question) {
      handleInkKey(event, surface, toolbar);
    }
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

  /**
   * Have the browser ask before the page is reloaded or closed. A save begun then may not
   * end, so this is the only way to keep the strokes. Listened for only when there are
   * changes, as a page with such a listener isn't kept for the Back button.
   */
  function askBeforeLeaving(event: BeforeUnloadEvent) {
    if (!saver?.isDirty()) return;
    event.preventDefault();
    // Older browsers go by this
    event.returnValue = true;
  }

  function guardLeaving() {
    const isUnsaved = !isDiscarded && (saver?.hasChanges() || surface?.input.state.active);
    if (isUnsaved) window.addEventListener('beforeunload', askBeforeLeaving);
    else window.removeEventListener('beforeunload', askBeforeLeaving);
  }

  /** The window went to a screen with other pixels, or the page was zoomed */
  function watchPixelRatio(onChange: () => void): () => void {
    let query: MediaQueryList;
    const changed = () => {
      watch();
      onChange();
    };
    const watch = () => {
      query?.removeEventListener('change', changed);
      query = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
      query.addEventListener('change', changed);
    };
    watch();
    return () => query.removeEventListener('change', changed);
  }

  onMount(() => {
    const canvas = mountSurface(surfaceHost, {
      drawing,
      newId: () => crypto.randomUUID(),
      clock: browserClock(window),
      label: $_('ink.canvasLabel'),
      onChange: () => {
        toolbar?.refresh();
        guardLeaving();
      },
    });
    const controls = mountToolbar(toolbarHost, canvas, {
      labels: labels(),
      formatNumber,
      touchOnly: window.matchMedia('(any-pointer: coarse)').matches && !window.matchMedia('(any-pointer: fine)').matches,
      onDone: handleDone,
      onCancel: handleCancel,
    });
    const saving = createDrawingSaver(canvas, onSave, isNew);
    [surface, toolbar, saver] = [canvas, controls, saving];
    canvas.layout();
    // The toolbar has just taken some of the height
    canvas.input.fit();

    const resizing = new ResizeObserver(() => canvas.layout());
    resizing.observe(surfaceHost);
    const stopWatching = watchPixelRatio(() => canvas.layout());
    document.addEventListener('keydown', handleDocumentKeydown);

    return () => {
      document.removeEventListener('keydown', handleDocumentKeydown);
      window.removeEventListener('beforeunload', askBeforeLeaving);
      stopWatching();
      resizing.disconnect();
      // Taken off the screen by something else, such as a lock whose save failed
      if (!isDiscarded && saving.isDirty()) {
        saving.save().catch(() => tellOnceUnlocked(translate('ink.lostOnLock')));
      }
      controls.destroy();
      canvas.destroy();
    };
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
    <!-- Not clipped: popovers and messages hang below it, over the canvas -->
    <div bind:this={toolbarHost} class="relative z-10 flex-shrink-0" inert={isSaving}></div>

    {#if error}
      <div
        role="alert"
        class="flex flex-shrink-0 items-start justify-between gap-3 bg-red-100 px-4 py-2 text-sm text-red-800 dark:bg-red-900 dark:text-red-100"
      >
        <span>{error}</span>
        <button type="button" class="flex-shrink-0 rounded p-1" aria-label={$_('ink.close')} on:click={() => (error = null)}>
          <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
          </svg>
        </button>
      </div>
    {/if}

    <div bind:this={surfaceHost} class="min-h-0 flex-1 overflow-hidden {forceMobileLayout ? '' : 'rounded-b-lg'}" inert={isSaving} data-testid="ink-canvas"></div>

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
