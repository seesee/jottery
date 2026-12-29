<script lang="ts">
  /**
   * The pages of an old version of a Drawing note, to look at. They are drawn from the
   * version's own files, never the note's. Make another one of this for another version.
   */
  import { onDestroy, onMount, tick } from 'svelte';
  import { _ } from 'svelte-i18n';
  import type { Drawing } from '../../../ink/src';
  import { loadDrawing } from '../services/inkService';
  import type { LoadedDrawing } from '../services/inkService';
  import { fetchPictures } from '../services/versionPictures';
  import type { PictureState } from '../services/versionPictures';
  import VersionPicturesStatus from './VersionPicturesStatus.svelte';
  import type { Attachment } from '../types';
  import { imageObjectUrl } from '../utils/safeObjectUrl';
  import { versionPages } from '../utils/versionPages';
  import DrawingPageThumbnail from './DrawingPageThumbnail.svelte';
  import InkCanvasHost from './InkCanvasHost.svelte';

  export let content: string;
  /** The content of the version shown next below in the list, or null if there is none */
  export let before: string | null;
  /** Those of the version */
  export let attachments: Attachment[];
  /** The ids asked of the server since the history was opened: see `fetchPictures` */
  export let session: Set<string> = new Set();
  /** Whether a page fills the view, to give it more room. To be read, not set. */
  export let isPageOpen: boolean = false;

  /** The page that fills the view */
  interface Open {
    index: number;
    kind: LoadedDrawing['kind'] | 'loading' | 'failed';
    drawing: Drawing | null;
    /** Of a page that isn't a drawing, or can't be shown as one */
    picture: string | null;
  }

  const lower = (id: string) => id.toLowerCase();
  /** For the ids of its elements */
  const name = crypto.randomUUID();

  let root: HTMLDivElement;
  let backButton: HTMLButtonElement;
  let canvas: InkCanvasHost | undefined;
  let states = new Map<string, PictureState | 'failed'>();
  let open: Open | null = null;
  let isGone = false;
  let stopFetching = () => {};

  $: isPageOpen = open !== null;
  $: result = versionPages(content, before);
  $: pages = result.pages;
  // A page can only be a picture. Anything else isn't fetched, and can't be shown.
  $: byId = new Map(attachments.filter(({ mimeType }) => mimeType.startsWith('image/')).map(attachment => [lower(attachment.id), attachment]));
  $: labelOf = (index: number) => pages[index].label || $_('drawingNote.pageLabel', { values: { number: index + 1 } });
  /** Of each page, in order. Undefined until its file was looked for. */
  $: shownStates = pages.map(({ attachmentId }) => (byId.has(lower(attachmentId)) ? states.get(lower(attachmentId)) : 'failed'));
  $: summary = summaryOf(result.changedCount, result.removedCount, $_);

  function summaryOf(changed: number, removed: number, format: typeof $_): string | null {
    if (changed && removed) return format('versionHistory.pagesChangedAndRemoved', { values: { changed, removed } });
    if (changed) return format('versionHistory.pagesChanged', { values: { count: changed } });
    return removed ? format('versionHistory.pagesRemoved', { values: { count: removed } }) : null;
  }

  function setState(id: string, state: PictureState | 'failed') {
    states = new Map(states).set(lower(id), state);
  }

  onMount(() => {
    const shown = new Set(pages.map(({ attachmentId }) => lower(attachmentId)));
    stopFetching = fetchPictures([...byId].filter(([id]) => shown.has(id)).map(([, attachment]) => attachment), session, setState);
  });

  onDestroy(() => {
    isGone = true;
    stopFetching();
    letGo();
  });

  function letGo() {
    if (open?.picture) URL.revokeObjectURL(open.picture);
    open = null;
  }

  async function openPage(index: number) {
    const attachment = byId.get(lower(pages[index].attachmentId));
    if (!attachment) return;
    const opening: Open = { index, kind: 'loading', drawing: null, picture: null };
    open = opening;
    const isWanted = () => !isGone && open === opening;
    await tick();
    backButton?.focus();

    let next = opening;
    try {
      const loaded = await loadDrawing(attachment);
      if (!isWanted()) return;
      next = {
        index,
        kind: loaded.kind,
        drawing: loaded.kind === 'drawing' ? loaded.drawing : null,
        picture: loaded.kind === 'drawing' || loaded.kind === 'missing' ? null : await imageObjectUrl(loaded.file),
      };
    } catch (error) {
      console.error('[VersionPagesView] Failed to open a page:', error);
      next = { ...opening, kind: 'failed' };
    }
    if (isWanted()) open = next;
    else if (next.picture) URL.revokeObjectURL(next.picture);
  }

  /** Back to the pages, with the focus on the one that was open */
  export async function closePage() {
    const index = open?.index;
    letGo();
    await tick();
    root?.querySelector<HTMLElement>(`[data-page="${index}"]`)?.focus();
  }

  /** Escape goes back to the pages first, and only from there closes the history */
  function handleKeydown(event: KeyboardEvent) {
    if (canvas?.handleKey(event) || event.key !== 'Escape' || event.defaultPrevented) return;
    event.preventDefault();
    event.stopPropagation();
    void closePage();
  }

  const NOTICE = 'flex aspect-[1000/1414] w-full flex-col items-center justify-center gap-2 rounded-sm bg-gray-100 p-2 text-center text-xs text-gray-700 dark:bg-gray-800 dark:text-gray-200';
</script>

<div bind:this={root} class="h-full" data-testid="version-pages">
  <!-- Each page says it too, in its own place, which would be read out again and again -->
  <div class="sr-only"><VersionPicturesStatus states={shownStates} /></div>
  {#if open}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="ink-theme-by-class flex h-full min-h-72 flex-col overflow-hidden rounded-md bg-white dark:bg-gray-800"
      role="group"
      aria-label={labelOf(open.index)}
      data-testid="version-page-open"
      on:keydown={handleKeydown}
    >
      <div class="flex flex-shrink-0 items-center gap-2 border-b border-gray-200 px-1 py-1 dark:border-gray-700">
        <button
          type="button"
          bind:this={backButton}
          class="flex min-h-11 flex-shrink-0 items-center gap-1 rounded-md px-3 text-sm text-gray-800 hover:bg-gray-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 dark:text-gray-100 dark:hover:bg-gray-700"
          on:click={closePage}
        >
          <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 19l-7-7 7-7" />
          </svg>
          {$_('versionHistory.backToPages')}
        </button>
        <p class="min-w-0 truncate text-sm text-gray-700 dark:text-gray-200">{labelOf(open.index)}</p>
      </div>

      {#if open.drawing}
        <InkCanvasHost
          bind:this={canvas}
          drawing={open.drawing}
          readOnly
          hideDoneCancel
          onSave={() => Promise.reject(new Error('A version cannot be drawn on'))}
          onCancel={closePage}
        />
      {:else}
        <div class="flex min-h-0 flex-1 flex-col items-center gap-3 overflow-auto bg-gray-200 p-4 dark:bg-gray-900">
          {#if open.kind === 'loading'}
            <p class="my-auto text-sm text-gray-700 dark:text-gray-200">{$_('editor.status.loading')}</p>
          {:else if open.kind !== 'plain'}
            <p class="flex-shrink-0 rounded-md bg-white px-4 py-3 text-center text-sm text-gray-800 shadow dark:bg-gray-700 dark:text-gray-100 {open.picture ? '' : 'my-auto'}">
              {$_(open.kind === 'newer' ? 'ink.newer'
                : open.kind === 'tooDetailed' ? 'ink.tooDetailed'
                : open.kind === 'missing' ? 'versionHistory.unreachable'
                : 'editor.errors.loadingAttachment')}
            </p>
          {/if}
          {#if open.picture}
            <img src={open.picture} alt={labelOf(open.index)} class="min-h-0 max-w-full flex-shrink object-contain" />
          {/if}
        </div>
      {/if}
    </div>
  {:else if pages.length === 0}
    <p class="py-8 text-center text-sm text-gray-600 dark:text-gray-400">{$_('versionHistory.noPages')}</p>
  {:else}
    {#if summary}
      <p class="mb-3 text-sm text-gray-700 dark:text-gray-300" data-testid="version-pages-summary">{summary}</p>
    {/if}
    <ol class="grid grid-cols-[repeat(auto-fill,minmax(8rem,1fr))] gap-4">
      {#each pages as page, index}
        {@const attachment = byId.get(lower(page.attachmentId))}
        {@const state = shownStates[index]}
        <li class="relative" data-testid="version-page">
          {#if attachment && state === 'here'}
            <button
              type="button"
              class="block w-full rounded border-2 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-gray-900 {page.changed ? 'border-blue-700 dark:border-blue-400' : 'border-gray-300 hover:border-gray-400 dark:border-gray-600 dark:hover:border-gray-400'}"
              aria-label="{$_('drawingNote.pageOf', { values: { current: index + 1, total: pages.length } })}: {labelOf(index)}"
              aria-describedby={page.changed ? `changed-${name}-${index}` : undefined}
              data-page={index}
              on:click={() => openPage(index)}
            >
              <DrawingPageThumbnail {attachment} onFailed={() => setState(page.attachmentId, 'failed')} />
            </button>
          {:else}
            <div class="rounded border-2 border-dashed {page.changed ? 'border-blue-700 dark:border-blue-400' : 'border-gray-400 dark:border-gray-500'}">
              <div class={NOTICE}>
                {#if state === 'fetching'}
                  <span class="h-6 w-6 animate-spin rounded-full border-b-2 border-blue-600 dark:border-blue-400" aria-hidden="true"></span>
                  <span>{$_('versionHistory.fetching')}</span>
                {:else if state === 'unreachable'}
                  <span>{$_('versionHistory.unreachable')}</span>
                {:else if state === 'not-on-server'}
                  <span>{$_('versionHistory.neverUploaded')}</span>
                {:else if state === 'failed'}
                  <span>{$_('editor.errors.loadingAttachment')}</span>
                {/if}
              </div>
            </div>
          {/if}
          {#if page.changed}
            <span class="pointer-events-none absolute left-1.5 top-1.5 rounded bg-blue-700 px-1.5 py-0.5 text-xs font-medium text-white">
              <span aria-hidden="true">{$_('versionHistory.changed')}</span>
              <span id="changed-{name}-{index}" class="sr-only">{$_('versionHistory.changedInVersion')}</span>
            </span>
          {/if}
          <p class="mt-1 truncate text-center text-xs text-gray-700 dark:text-gray-200" title={labelOf(index)}>{labelOf(index)}</p>
        </li>
      {/each}
    </ol>
  {/if}
</div>
