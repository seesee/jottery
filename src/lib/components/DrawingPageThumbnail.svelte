<script lang="ts">
  /** A small picture of a page's file, which is read once the page comes into view */
  import { onDestroy, onMount } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { NotFoundError } from '../errors';
  import { attachmentService } from '../services/attachmentService';
  import { arrivedAttachments } from '../stores/appStore';
  import type { Attachment } from '../types';
  import { imageObjectUrl } from '../utils/safeObjectUrl';

  /** Null for a page that isn't saved yet, undefined for one whose file the note doesn't list */
  export let attachment: Attachment | null | undefined;
  /** The file is there, but can't be read or shown */
  export let onFailed: () => void = () => {};

  let element: HTMLDivElement;
  let url: string | null = null;
  let isMissing = false;
  let isSeen = false;
  let isGone = false;
  /** The file that `url` shows, or is about to */
  let shownId: string | null = null;

  $: if (isSeen) void show(attachment);
  // The file may come after the note
  $: if (isMissing && attachment && $arrivedAttachments.has(attachment.data)) {
    shownId = null;
    void show(attachment);
  }

  async function show(from: Attachment | null | undefined) {
    if (from && from.id === shownId) return;
    shownId = from?.id ?? null;
    let next: string | null = null;
    let isAbsent = from === undefined;
    if (from) {
      try {
        next = await attachmentService.getThumbnailData(from)
          ?? await imageObjectUrl(await attachmentService.getAttachmentData(from));
      } catch (error) {
        isAbsent = error instanceof NotFoundError;
        if (!isAbsent) console.error('[DrawingPageThumbnail] Failed to show a page:', error);
      }
    }
    if (isGone || shownId !== (from?.id ?? null)) {
      if (next) URL.revokeObjectURL(next);
      return;
    }
    // The old one until now, or it would flicker with every save
    if (url) URL.revokeObjectURL(url);
    url = next;
    isMissing = isAbsent;
    if (from && !next && !isAbsent) onFailed();
  }

  onMount(() => {
    const seeing = new IntersectionObserver(entries => {
      if (!entries.some(entry => entry.isIntersecting)) return;
      isSeen = true;
      seeing.disconnect();
    }, { rootMargin: '200px' });
    seeing.observe(element);
    return () => seeing.disconnect();
  });

  onDestroy(() => {
    isGone = true;
    if (url) URL.revokeObjectURL(url);
  });
</script>

<!-- The paper is white in any theme -->
<div bind:this={element} class="flex aspect-[1000/1414] w-full items-center justify-center overflow-hidden rounded-sm bg-white p-1.5">
  {#if url}
    <img src={url} alt="" class="max-h-full max-w-full object-contain" draggable="false" on:error={onFailed} />
  {:else if isMissing}
    <svg class="h-8 w-8 text-gray-500" fill="none" stroke="currentColor" viewBox="0 0 24 24" role="img" aria-label={$_('ink.notSynced')}>
      <title>{$_('ink.notSynced')}</title>
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="1.5" d="M7 18a4 4 0 01-.500-7.970 6 6 0 0111.600-1.500A4.500 4.500 0 0117.500 18M12 11v8m0 0l-3-3m3 3l3-3" />
    </svg>
  {/if}
</div>
