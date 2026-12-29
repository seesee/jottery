<script lang="ts" module>
  import type { InputState } from '../../../ink/src';

  /** What the user draws with, to go on with it on another page */
  export type InkTools = Pick<InputState, 'tool' | 'styles' | 'fingerDraws'>;
</script>

<script lang="ts">
  /**
   * The drawing canvas with its toolbar, and saving what is on it. It fills a column that
   * is as high as there is room, inside an element with the class `ink-theme-by-class`.
   * For another drawing, make another one.
   */
  import { onMount } from 'svelte';
  import { _, locale } from 'svelte-i18n';
  import type { Drawing, Tool } from '../../../ink/src';
  import { browserClock, handleInkKey, mountSurface, mountToolbar } from '../../../ink/src/ui';
  import type { Surface, Toolbar, ToolbarLabels } from '../../../ink/src/ui';
  import '../../../ink/src/ui/ink.css';
  import { createDrawingSaver, drawingErrorKey } from '../utils/drawingFlow';
  import type { CancelQuestion, DrawingSaver } from '../utils/drawingFlow';
  import { tellOnceUnlocked } from '../utils/pendingSave';
  import { translate } from '../utils/translate';

  /** As loaded. Only a drawing that was loaded can be opened, so none is saved over unseen. */
  export let drawing: Drawing;
  /** Rejects if the drawing couldn't be saved */
  export let onSave: (drawing: Drawing) => Promise<void>;
  /** Whether the note doesn't have it yet. It then isn't saved while there is nothing on it. */
  export let isNew: boolean = false;
  /** Why it couldn't be saved where it was drawn, if that is why it is shown here */
  export let failure: unknown = undefined;
  export let readOnly: boolean = false;
  /** Whether a save is under way that nothing should be drawn during */
  export let isSaving: boolean = false;
  export let hideDoneCancel: boolean = false;
  export let isRounded: boolean = false;
  export let tools: InkTools | null = null;
  export let onDone: () => void = () => {};
  export let onCancel: () => void = () => {};
  /** The drawing, or whether something is being drawn, has changed */
  export let onChange: () => void = () => {};
  export let onOverflow: () => void = () => {};
  /** This was taken off the screen, and a last save failed */
  export let onLost: (drawing: Drawing, reason: unknown) => void = () => tellOnceUnlocked(translate('ink.lostOnLock'));

  const TEXT_LABELS = [
    'pen', 'pencil', 'shade', 'eraser', 'areaEraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse', 'shapes',
    'colour', 'customColour', 'width', 'opacity', 'paper', 'plain', 'ruled', 'grid', 'dots', 'undo', 'redo',
    'fingerDraws', 'fit', 'zoomIn', 'zoomOut', 'duplicate', 'deleteSelection', 'done', 'cancel', 'drawingFull',
    'pageEdge', 'style', 'more', 'hue', 'saturationBrightness', 'saturation', 'brightness',
  ] as const satisfies readonly (keyof ToolbarLabels)[];
  /** In the order of the palette */
  const COLOURS = ['black', 'grey', 'red', 'orange', 'yellow', 'green', 'blue', 'purple'];

  let toolbarHost: HTMLDivElement;
  let surfaceHost: HTMLDivElement;
  let surface: Surface | undefined;
  let toolbar: Toolbar | undefined;
  let saver: DrawingSaver | undefined;
  let isDiscarded = false;
  let isGone = false;
  let error: string | null = failure === undefined ? null : $_(drawingErrorKey(failure));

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
      console.error('[InkCanvasHost] Failed to save the drawing:', reason);
      error = $_(drawingErrorKey(reason));
      throw reason;
    } finally {
      guardLeaving();
    }
  }

  /** What to ask before Cancel: see `DrawingSaver` */
  export function cancelQuestion(): CancelQuestion | null {
    return saver?.cancelQuestion() ?? null;
  }

  /** Leave what is unsaved unsaved, or not after all */
  export function discard(isDiscarding = true): void {
    isDiscarded = isDiscarding;
    guardLeaving();
  }

  /** Have the note as if the canvas had never been opened. If this rejects, the canvas says so. */
  export async function revert(): Promise<void> {
    try {
      await saver?.revert();
    } catch (reason) {
      console.error('[InkCanvasHost] Failed to take the drawing back:', reason);
      error = $_('ink.revertFailed');
      throw reason;
    } finally {
      guardLeaving();
    }
  }

  /** Whether anything would be lost now, a stroke in progress included */
  export function hasUnsaved(): boolean {
    return !isDiscarded && !!(saver?.hasChanges() || surface?.input.state.active);
  }

  /** Whether something is being drawn, which a save would end */
  export function isActive(): boolean {
    return !!surface?.input.state.active;
  }

  /** Whether there is nothing on it, nor about to be */
  export function isBlank(): boolean {
    return !isActive() && (surface?.session.drawing() ?? drawing).strokes.length === 0;
  }

  export function currentTools(): InkTools | null {
    if (!surface || readOnly) return null;
    const { tool, styles, fingerDraws } = surface.input.state;
    return { tool, styles: { ...styles }, fingerDraws };
  }

  export function focus(): void {
    surface?.element.focus({ preventScroll: true });
  }

  /** For keys pressed while the focus is around the canvas */
  export function handleKey(event: KeyboardEvent): boolean {
    return !!surface && !!toolbar && handleInkKey(event, surface, toolbar);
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
    if (!isGone && hasUnsaved()) window.addEventListener('beforeunload', askBeforeLeaving);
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
      readOnly,
      onChange: () => {
        toolbar?.refresh();
        guardLeaving();
        onChange();
      },
      onOverflow: () => onOverflow(),
    });
    const controls = mountToolbar(toolbarHost, canvas, {
      labels: labels(),
      formatNumber,
      touchOnly: window.matchMedia('(any-pointer: coarse)').matches && !window.matchMedia('(any-pointer: fine)').matches,
      hideDoneCancel,
      onDone: () => onDone(),
      onCancel: () => onCancel(),
    });
    // After the toolbar, which sets the styles it starts with
    if (tools && !readOnly) {
      for (const tool of Object.keys(tools.styles) as Tool[]) canvas.input.setStyle(tool, tools.styles[tool]);
      canvas.input.setTool(tools.tool);
      canvas.input.setFingerDraws(tools.fingerDraws);
      controls.refresh();
    }
    const saving = createDrawingSaver(canvas, onSave, isNew, failure !== undefined);
    [surface, toolbar, saver] = [canvas, controls, saving];
    canvas.layout();
    // The toolbar has just taken some of the height
    canvas.input.fit();
    guardLeaving();

    const resizing = new ResizeObserver(() => canvas.layout());
    resizing.observe(surfaceHost);
    const stopWatching = watchPixelRatio(() => canvas.layout());

    return () => {
      isGone = true;
      window.removeEventListener('beforeunload', askBeforeLeaving);
      stopWatching();
      resizing.disconnect();
      // Taken off the screen by something else, such as a lock whose save failed
      if (!isDiscarded && saving.isDirty()) {
        saving.save().catch(reason => onLost(canvas.session.drawing(), reason));
      }
      controls.destroy();
      canvas.destroy();
    };
  });
</script>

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

<div bind:this={surfaceHost} class="min-h-0 flex-1 overflow-hidden {isRounded ? 'rounded-b-lg' : ''}" inert={isSaving} data-testid="ink-canvas"></div>
