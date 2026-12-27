<script lang="ts" module>
  import type { Drawing as LostDrawing } from '../../../ink/src';
  import type { OpenDrawing as LostTarget } from '../utils/drawingFlow';

  /** A page was taken off the screen with strokes that couldn't be saved. They would go to `target`. */
  export type DrawingNoteLost = (drawing: LostDrawing, target: LostTarget | null, reason: unknown) => void;
</script>

<script lang="ts">
  /**
   * A Drawing note: its pages, one of them on the canvas. What is saved, and where, is in
   * `drawingPages.ts`. Make another one of this for another note.
   */
  import { onDestroy, tick } from 'svelte';
  import { _ } from 'svelte-i18n';
  import type { Drawing } from '../../../ink/src';
  import { EDITOR_AUTOSAVE_DELAY_MS } from '../constants';
  import { arrivedAttachments, clearSelection } from '../stores/appStore';
  import type { Attachment, DecryptedNote } from '../types';
  import { drawingErrorKey } from '../utils/drawingFlow';
  import type { EditorHooks } from '../utils/drawingFlow';
  import { DrawingPages } from '../utils/drawingPages';
  import type { PageState } from '../utils/drawingPages';
  import { createSaveQueue } from '../utils/editorSession';
  import { tellOnceUnlocked } from '../utils/pendingSave';
  import { imageObjectUrl } from '../utils/safeObjectUrl';
  import { toast } from '../utils/toast.svelte';
  import { translate } from '../utils/translate';
  import ConfirmModal from './ConfirmModal.svelte';
  import DrawingPageThumbnail from './DrawingPageThumbnail.svelte';
  import InkCanvasHost from './InkCanvasHost.svelte';
  import type { InkTools } from './InkCanvasHost.svelte';

  export let note: Pick<DecryptedNote, 'id'>;
  export let content: string;
  export let attachments: Attachment[];
  export let readonly: boolean = false;
  export let forceMobileLayout: boolean = false;
  export let hooks: EditorHooks;
  export let onLost: DrawingNoteLost = () => tellOnceUnlocked(translate('ink.lostOnLock'));

  /** What is shown of a page. Another object, and so another canvas, each time one is opened. */
  interface View {
    drawing: Drawing | null;
    picture: string | null;
    status: PageState['status'] | 'failed';
  }

  const noteId = note.id;
  // It may be called once this has gone, when the pane has another note
  const tellLost = onLost;
  const model = new DrawingPages(hooks, noteId);
  model.readOnly = readonly;
  /** Going from page to page, and what else must not happen meanwhile */
  const inTurn = createSaveQueue();

  let pages: PageState[] = [];
  let current = 0;
  let hasOtherText = false;
  let view: View | null = null;
  let isBusy = false;
  let isGone = false;
  let isBlank = true;
  let tools: InkTools | null = null;

  let root: HTMLDivElement;
  let canvasArea: HTMLDivElement;
  let canvas: InkCanvasHost | undefined;

  /** A name being typed, for the note or for a page in the list */
  let draft: { key: string; text: string; isInList: boolean } | null = null;
  let draftTimer: ReturnType<typeof setTimeout> | undefined;
  let menuKey: string | null = null;
  let focusedKey: string | null = null;
  let pageToDelete: string | null = null;

  $: currentPage = pages[current] as PageState | undefined;
  $: roving = pages.some(({ key }) => key === focusedKey) ? focusedKey : currentPage?.key;
  $: position = $_('drawingNote.pageOf', { values: { current: current + 1, total: pages.length } });
  $: isEmptyNote = !readonly && pages.length === 1 && currentPage?.status === 'new';
  $: byId = new Map(attachments.map(attachment => [attachment.id, attachment]));

  // Not another note's, as this goes
  $: if (note.id === noteId) followNote(content, attachments);
  $: void followReadOnly(readonly);
  $: if (view?.status === 'missing' && $arrivedAttachments.size > 0) void showArrived($arrivedAttachments);

  void load();

  async function load() {
    await model.load(content, attachments);
    await inTurn(() => show(0));
  }

  /** Show what the model has */
  function refresh() {
    ({ pages, current, hasOtherText } = model);
  }

  function followNote(content: string, attachments: Attachment[]) {
    model.follow(content, attachments);
    refresh();
    goOnIfReplaced();
  }

  /**
   * The open page was changed elsewhere: what was drawn on it here becomes a page of its
   * own, and without that, what there is now is shown. Not in the middle of a stroke.
   */
  function goOnIfReplaced() {
    if (!view || !model.isReplaced || canvas?.isActive()) return;
    void inTurn(async () => {
      if (isGone || !model.isReplaced) return;
      try {
        if (canvas?.hasUnsaved()) await canvas.saveNow();
      } catch {
        // The canvas says why, and still has it
        return;
      }
      if (model.isReplaced) await withFocusKept(() => show(model.pageToShow()));
    });
  }

  async function followReadOnly(isReadOnly: boolean) {
    if (isReadOnly === model.readOnly) return;
    await inTurn(async () => {
      if (isGone || readonly === model.readOnly || !(await leavePage())) return;
      model.readOnly = readonly;
      draft = null;
      menuKey = null;
      await withFocusKept(() => show(model.current));
    });
  }

  function showArrived(arrived: ReadonlySet<string>) {
    return inTurn(async () => {
      const id = model.pages[model.current]?.attachmentId;
      if (!isGone && view?.status === 'missing' && id && arrived.has(id)) await show(model.current);
    });
  }

  /** Only once what is on the canvas is saved */
  async function show(index: number): Promise<void> {
    let next: View;
    try {
      const drawing = await model.open(index);
      const status = model.pages[model.current].status;
      next = { drawing, status, picture: !drawing && model.picture ? await imageObjectUrl(model.picture) : null };
    } catch (error) {
      console.error('[DrawingNoteEditor] Failed to open a page:', error);
      next = { drawing: null, status: 'failed', picture: null };
    }
    if (view?.picture) URL.revokeObjectURL(view.picture);
    if (isGone) {
      if (next.picture) URL.revokeObjectURL(next.picture);
      return;
    }
    view = next;
    isBlank = !next.drawing?.strokes.length;
    refresh();
    await tick();
    root?.querySelector('[data-testid="drawing-page"][aria-current]')?.scrollIntoView({ block: 'nearest' });
    // It may have changed while its file was read
    goOnIfReplaced();
  }

  /** Save the open page, and remember what it was drawn with. Returns false if that failed. */
  async function leavePage(): Promise<boolean> {
    try {
      await canvas?.saveNow();
      tools = canvas?.currentTools() ?? tools;
      return true;
    } catch {
      // The canvas says why, and still has it
      return false;
    }
  }

  /**
   * Nothing can be drawn while the page changes, so the canvas can't have the focus. But
   * keys should still come here, and not go to the note list.
   */
  async function withFocusKept(change: () => Promise<unknown>): Promise<void> {
    const hadFocus = canvasArea?.contains(document.activeElement);
    if (hadFocus) root.focus({ preventScroll: true });
    isBusy = true;
    try {
      await change();
    } finally {
      isBusy = false;
      await tick();
      if (hadFocus && !isGone && document.activeElement === root) canvas?.focus();
    }
  }

  /** Go to a page, once the open one is saved */
  function goTo(find: () => number): Promise<void> {
    menuKey = null;
    return inTurn(() => withFocusKept(async () => {
      if (isGone || !(await leavePage())) return;
      const index = find();
      if (index !== model.current || model.isReplaced) await show(index);
      else refresh();
    }));
  }

  const indexOf = (key: string) => {
    const index = model.pages.findIndex(page => page.key === key);
    return index === -1 ? model.current : index;
  };
  const addPage = () => goTo(() => model.addPage());
  const goToNext = () => goTo(() => (model.current + 1 < model.pages.length ? model.current + 1 : model.addPage()));

  /** Make a change to the pages, and say so if it failed */
  async function change(task: () => Promise<void>): Promise<void> {
    try {
      await task();
    } catch (error) {
      console.error('[DrawingNoteEditor] Failed to change the pages:', error);
      const key = drawingErrorKey(error);
      toast.error($_(key === 'ink.saveFailed' ? 'editor.errors.updateFailed' : key));
    } finally {
      refresh();
    }
  }

  function movePage(key: string, by: number) {
    void inTurn(() => change(async () => {
      const index = model.pages.findIndex(page => page.key === key);
      if (index !== -1) await model.movePage(index, Math.min(model.pages.length - 1, Math.max(0, index + by)));
    }));
  }

  function deletePage() {
    const key = pageToDelete;
    pageToDelete = null;
    menuKey = null;
    if (!key) return;
    void inTurn(() => withFocusKept(() => change(async () => {
      const isOpen = model.pages[model.current]?.key === key;
      // So that earlier versions have all of it
      if (isOpen && !(await leavePage())) return;
      const index = model.pages.findIndex(page => page.key === key);
      if (index === -1) return;
      await model.removePage(index);
      if (isOpen) await show(model.current);
    })));
  }

  // --- Names

  function type(key: string, text: string, isInList: boolean) {
    draft = { key, text, isInList };
    clearTimeout(draftTimer);
    draftTimer = setTimeout(() => void saveName(), EDITOR_AUTOSAVE_DELAY_MS);
  }

  const isNameUnsaved = () => {
    const text = draft?.text.trim();
    return !!text && !!draft && text !== model.pages.find(({ key }) => key === draft?.key)?.label;
  };

  /** Save the name being typed. The field keeps it until `closeName`. */
  async function saveName(): Promise<void> {
    clearTimeout(draftTimer);
    if (!draft || !isNameUnsaved()) return;
    const { key, text } = draft;
    const index = model.pages.findIndex(page => page.key === key);
    if (index === -1) return;
    try {
      await model.renamePage(index, text);
    } catch (error) {
      console.error('[DrawingNoteEditor] Failed to save a name:', error);
      tellOnceUnlocked(translate('editor.saveFailed'));
    } finally {
      refresh();
    }
  }

  async function closeName() {
    const closed = draft;
    await saveName();
    if (draft === closed && !isNameUnsaved()) draft = null;
    // Cleared, or the same: nothing to keep
    if (draft && !draft.text.trim()) draft = null;
  }

  function handleNameKeydown(event: KeyboardEvent) {
    if (event.isComposing || (event.key !== 'Enter' && event.key !== 'Escape')) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.key === 'Escape') {
      clearTimeout(draftTimer);
      draft = null;
    }
    if (draft?.isInList || event.key === 'Escape') void closeName();
    root.focus({ preventScroll: true });
  }

  function focusNow(node: HTMLInputElement) {
    node.focus();
    node.select();
  }

  /** The menu may open below the end of the list */
  function showWhole(node: HTMLElement) {
    node.scrollIntoView({ block: 'nearest' });
  }

  // --- What the editor pane asks

  /**
   * Save what is unsaved, without waiting for anything else. If this rejects, the canvas
   * says why, and still has what was drawn.
   */
  export async function saveNow(): Promise<void> {
    const naming = saveName();
    try {
      await canvas?.saveNow();
    } finally {
      await naming;
    }
  }

  export function hasUnsaved(): boolean {
    return !!canvas?.hasUnsaved() || isNameUnsaved();
  }

  onDestroy(() => {
    isGone = true;
    // The canvas does the same for what is on it
    void saveName();
    if (view?.picture) URL.revokeObjectURL(view.picture);
  });

  // --- Keys

  /**
   * The app's shortcuts are heard on the window, and those of a single key would act on
   * the notes beside this. They stop here. With Ctrl, Alt or Cmd they still work.
   */
  function handleKeydown(event: KeyboardEvent) {
    if (menuKey && event.key === 'Escape' && !event.defaultPrevented) {
      event.preventDefault();
      event.stopPropagation();
      menuKey = null;
      return;
    }
    if (!isBusy) canvas?.handleKey(event);
    if (!event.ctrlKey && !event.metaKey && !event.altKey && event.key !== 'Escape') event.stopPropagation();
  }

  function handleListKeydown(event: KeyboardEvent) {
    const buttons = [...(event.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[data-testid="drawing-page"]')];
    const at = buttons.indexOf(document.activeElement as HTMLElement);
    if (at === -1 || event.ctrlKey || event.metaKey || event.altKey) return;
    const to = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: buttons.length - 1 }[event.key];
    if (to === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    buttons[Math.min(buttons.length - 1, Math.max(0, to))].focus();
  }

  const nameOf = (page: PageState, index: number, wording: (number: number) => string) => page.label || wording(index + 1);
  $: pageLabel = (number: number) => $_('drawingNote.pageLabel', { values: { number } });

  const ICON_BUTTON = 'flex h-11 w-11 flex-shrink-0 items-center justify-center rounded-md text-gray-700 hover:bg-gray-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 disabled:cursor-not-allowed disabled:opacity-40 dark:text-gray-200 dark:hover:bg-gray-700';
  const MENU_BUTTON = 'w-full rounded px-2 py-2 text-left text-xs text-gray-800 hover:bg-gray-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 disabled:cursor-not-allowed disabled:opacity-40 dark:text-gray-100 dark:hover:bg-gray-600';
  const FIELD = 'w-full min-w-0 rounded border border-gray-300 bg-white px-2 text-gray-900 focus:outline-none focus:ring-2 focus:ring-blue-500 dark:border-gray-600 dark:bg-gray-800 dark:text-gray-100';
</script>

{#snippet dots()}
  <svg class="h-5 w-5" fill="currentColor" viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="5" r="2" /><circle cx="12" cy="12" r="2" /><circle cx="12" cy="19" r="2" />
  </svg>
{/snippet}

{#snippet plus()}
  <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 5v14m7-7H5" />
  </svg>
{/snippet}

{#snippet menu(page: PageState, index: number)}
  <div class="rounded-md border border-gray-300 bg-gray-100 p-1 dark:border-gray-600 dark:bg-gray-700" data-testid="drawing-page-menu" use:showWhole>
    <button type="button" class={MENU_BUTTON} on:click={() => { menuKey = null; draft = { key: page.key, text: page.label, isInList: true }; }}>
      {$_('drawingNote.renamePage')}
    </button>
    <button type="button" class={MENU_BUTTON} disabled={index === 0} on:click={() => movePage(page.key, -1)}>
      {$_('drawingNote.movePageUp')}
    </button>
    <button type="button" class={MENU_BUTTON} disabled={index === pages.length - 1} on:click={() => movePage(page.key, 1)}>
      {$_('drawingNote.movePageDown')}
    </button>
    <button type="button" class="{MENU_BUTTON} !text-red-700 dark:!text-red-300" on:click={() => (pageToDelete = page.key)}>
      {$_('drawingNote.deletePage')}
    </button>
  </div>
{/snippet}

{#snippet pageNameField(page: PageState, index: number)}
  <input
    type="text"
    class="{FIELD} py-1 text-sm"
    aria-label={$_('drawingNote.renamePage')}
    placeholder={pageLabel(index + 1)}
    value={draft?.text ?? page.label}
    use:focusNow
    on:input={event => type(page.key, event.currentTarget.value, true)}
    on:blur={closeName}
    on:keydown={handleNameKeydown}
  />
{/snippet}

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  bind:this={root}
  class="ink-theme-by-class flex h-full min-h-0 flex-col focus:outline-none"
  role="group"
  aria-label={$_('drawingNote.typeName')}
  aria-busy={isBusy}
  tabindex="-1"
  data-testid="drawing-note-editor"
  on:keydown={handleKeydown}
>
  <span class="sr-only" role="status">{position}</span>

  <div class="relative flex flex-shrink-0 items-center gap-1 border-b border-gray-200 px-2 py-1 dark:border-gray-700">
    <input
      type="text"
      class="{FIELD} {forceMobileLayout ? 'h-11 flex-1 text-base' : 'max-w-md py-1.5 text-sm font-medium'}"
      aria-label={$_('drawingNote.name')}
      placeholder={$_('drawingNote.name')}
      readonly={readonly}
      value={draft && !draft.isInList ? draft.text : pages[0]?.label ?? ''}
      data-testid="drawing-name"
      on:input={event => pages[0] && type(pages[0].key, event.currentTarget.value, false)}
      on:blur={closeName}
      on:keydown={handleNameKeydown}
    />

    {#if forceMobileLayout}
      <button
        type="button"
        class={ICON_BUTTON}
        aria-label={$_('drawingNote.previousPage')}
        title={$_('drawingNote.previousPage')}
        disabled={current === 0}
        on:click={() => goTo(() => Math.max(0, model.current - 1))}
      >
        <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M14 6l-6 6 6 6" />
        </svg>
      </button>
      <span class="flex-shrink-0 whitespace-nowrap text-xs tabular-nums text-gray-700 dark:text-gray-200" aria-hidden="true" data-testid="drawing-page-position">{position}</span>
      <button
        type="button"
        class={ICON_BUTTON}
        aria-label={$_('drawingNote.nextPage')}
        title={$_('drawingNote.nextPage')}
        disabled={current === pages.length - 1}
        on:click={() => goTo(() => Math.min(model.pages.length - 1, model.current + 1))}
      >
        <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10 6l6 6-6 6" />
        </svg>
      </button>
      {#if !readonly && currentPage}
        <button type="button" class={ICON_BUTTON} aria-label={$_('drawingNote.addPage')} title={$_('drawingNote.addPage')} data-testid="btn-add-page" on:click={addPage}>
          {@render plus()}
        </button>
        <button
          type="button"
          class="{ICON_BUTTON} !w-8"
          aria-label="{$_('ink.more')}: {nameOf(currentPage, current, pageLabel)}"
          aria-expanded={menuKey === currentPage.key}
          on:click={() => (menuKey = menuKey ? null : currentPage?.key ?? null)}
        >
          {@render dots()}
        </button>
        {#if menuKey === currentPage.key || (draft?.isInList && draft.key === currentPage.key)}
          <!-- Over the canvas's own controls -->
          <div class="absolute right-2 top-full z-30 mt-1 w-56 rounded-md bg-white shadow-lg dark:bg-gray-800">
            {#if menuKey}{@render menu(currentPage, current)}{:else}{@render pageNameField(currentPage, current)}{/if}
          </div>
        {/if}
      {/if}
    {/if}
  </div>

  {#if hasOtherText}
    <p class="flex-shrink-0 border-b border-gray-200 bg-amber-50 px-3 py-1.5 text-xs text-amber-900 dark:border-gray-700 dark:bg-amber-900/30 dark:text-amber-100">
      {$_('drawingNote.otherText')}
    </p>
  {/if}

  <div class="flex min-h-0 flex-1">
    {#if !forceMobileLayout}
      <nav class="flex w-36 flex-shrink-0 flex-col border-r border-gray-200 bg-gray-50 dark:border-gray-700 dark:bg-gray-800" aria-label={$_('drawingNote.pages')}>
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <ol class="min-h-0 flex-1 space-y-3 overflow-y-auto p-3" on:keydown={handleListKeydown}>
          {#each pages as page, index (page.key)}
            <li>
              <div class="relative">
                <button
                  type="button"
                  class="block w-full scroll-my-3 rounded border-2 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-gray-800 {index === current ? 'border-blue-600 dark:border-blue-400' : 'border-gray-300 hover:border-gray-400 dark:border-gray-600 dark:hover:border-gray-400'}"
                  aria-label="{$_('drawingNote.pageOf', { values: { current: index + 1, total: pages.length } })}: {nameOf(page, index, pageLabel)}"
                  aria-current={index === current ? 'page' : undefined}
                  tabindex={page.key === roving ? 0 : -1}
                  data-testid="drawing-page"
                  on:focus={() => (focusedKey = page.key)}
                  on:click={() => goTo(() => indexOf(page.key))}
                >
                  <DrawingPageThumbnail attachment={page.attachmentId === null ? null : byId.get(page.attachmentId)} />
                </button>
                {#if !readonly}
                  <button
                    type="button"
                    class="absolute right-1 top-1 flex h-7 w-7 items-center justify-center rounded bg-gray-100/90 text-gray-700 hover:bg-gray-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                    aria-label="{$_('ink.more')}: {nameOf(page, index, pageLabel)}"
                    aria-expanded={menuKey === page.key}
                    tabindex={page.key === roving ? 0 : -1}
                    on:click={() => (menuKey = menuKey === page.key ? null : page.key)}
                  >
                    {@render dots()}
                  </button>
                {/if}
              </div>
              <div class="mt-1">
                {#if draft?.isInList && draft.key === page.key}
                  {@render pageNameField(page, index)}
                {:else}
                  <p class="truncate text-center text-xs text-gray-700 dark:text-gray-200" title={nameOf(page, index, pageLabel)}>{nameOf(page, index, pageLabel)}</p>
                {/if}
                {#if menuKey === page.key && !readonly}{@render menu(page, index)}{/if}
              </div>
            </li>
          {/each}
        </ol>
        {#if !readonly}
          <button
            type="button"
            class="flex min-h-11 flex-shrink-0 items-center justify-center gap-1 border-t border-gray-200 px-2 text-sm text-gray-800 hover:bg-gray-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-blue-500 dark:border-gray-700 dark:text-gray-100 dark:hover:bg-gray-700"
            data-testid="btn-add-page"
            on:click={addPage}
          >
            {@render plus()}
            {$_('drawingNote.addPage')}
          </button>
        {/if}
      </nav>
    {/if}

    <div bind:this={canvasArea} class="relative flex min-h-0 min-w-0 flex-1 flex-col">
      {#if view}
        {#key view}
          {#if view.drawing}
            <InkCanvasHost
              bind:this={canvas}
              drawing={view.drawing}
              onSave={drawing => model.saveCurrent(drawing)}
              isNew={view.status === 'new'}
              readOnly={model.readOnly}
              isSaving={isBusy}
              hideDoneCancel
              {tools}
              onCancel={clearSelection}
              onChange={() => {
                isBlank = canvas?.isBlank() ?? isBlank;
                goOnIfReplaced();
              }}
              onOverflow={goToNext}
              onLost={(drawing, reason) => tellLost(drawing, model.target, reason)}
            />
          {:else}
            <div class="flex min-h-0 flex-1 flex-col items-center gap-3 overflow-auto bg-gray-200 p-4 dark:bg-gray-900" data-testid="drawing-page-notice">
              {#if view.status !== 'plain'}
                <p class="flex-shrink-0 rounded-md bg-white px-4 py-3 text-center text-sm text-gray-800 shadow dark:bg-gray-700 dark:text-gray-100 {view.picture ? '' : 'my-auto'}">
                  {$_(view.status === 'newer' ? 'ink.newer'
                    : view.status === 'tooDetailed' ? 'ink.tooDetailed'
                    : view.status === 'missing' ? 'ink.notSynced'
                    : 'editor.errors.loadingAttachment')}
                </p>
              {/if}
              {#if view.picture}
                <img src={view.picture} alt={currentPage ? nameOf(currentPage, current, pageLabel) : ''} class="min-h-0 max-w-full flex-shrink object-contain" />
              {/if}
            </div>
          {/if}
        {/key}
      {/if}

      {#if isEmptyNote && isBlank && view?.drawing}
        <!-- On the paper, which is white in any theme -->
        <p class="pointer-events-none absolute inset-x-4 top-1/2 text-center text-sm text-gray-500">{$_('drawingNote.empty')}</p>
      {/if}
      {#if isBusy}
        <p class="saving pointer-events-none absolute left-1/2 top-1/2 z-20 -translate-x-1/2 rounded-lg bg-white px-4 py-3 text-sm text-gray-900 shadow-xl dark:bg-gray-800 dark:text-gray-100">{$_('ink.saving')}</p>
      {/if}
    </div>
  </div>
</div>

<!-- Its keys are its own, too -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div on:keydown|stopPropagation>
  <ConfirmModal
    show={pageToDelete !== null}
    title={$_('drawingNote.deletePageTitle')}
    message={$_('drawingNote.deletePageMessage')}
    confirmText={$_('drawingNote.deletePage')}
    cancelText={$_('common.cancel')}
    onConfirm={deletePage}
    onCancel={() => (pageToDelete = null)}
  />
</div>

<style>
  /* Most saves are done before anyone could read it */
  .saving {
    animation: appear 0.1s 0.4s both;
  }

  @keyframes appear {
    from {
      opacity: 0;
    }
  }
</style>
