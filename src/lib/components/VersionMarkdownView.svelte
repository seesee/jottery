<script lang="ts">
  /**
   * An old version of a Markdown note as its preview, to look at: nothing in it can be
   * followed, ticked or edited. Its pictures are the version's own files, never the note's.
   * Make another one of this for another version.
   */
  import { onDestroy, onMount } from 'svelte';
  import { get } from 'svelte/store';
  import { _ } from 'svelte-i18n';
  import { keyManager } from '../services/keyManager';
  import { fetchPictures } from '../services/versionPictures';
  import type { PictureState } from '../services/versionPictures';
  import { notes, settings } from '../stores/appStore';
  import type { Attachment, HighlightJsInstance } from '../types';
  import { findAttachmentByFilename, resolveAttachmentPreviews } from '../utils/attachmentPreviewResolver';
  import { renderMarkdown } from '../utils/markdownPreview';
  import VersionPicturesStatus from './VersionPicturesStatus.svelte';

  export let content: string;
  /** Those of the version */
  export let attachments: Attachment[];
  /** The ids asked of the server since the history was opened: see `fetchPictures` */
  export let session: Set<string> = new Set();

  /** An id, with its hyphens or without */
  const ID = /[0-9a-f]{8}-?(?:[0-9a-f]{4}-?){3}[0-9a-f]{12}/gi;
  const plain = (id: string) => id.toLowerCase().replaceAll('-', '');
  /** Every way that each id is written in the text */
  const written = new Map<string, Set<string>>();
  for (const [id] of content.matchAll(ID)) written.set(plain(id), (written.get(plain(id)) ?? new Set()).add(id));

  let host: HTMLDivElement;
  let hljs: HighlightJsInstance | null = null;
  let states = new Map<string, PictureState>();
  /** Of the pictures on the screen */
  let blobUrls = new Set<string>();
  let isGone = false;
  let isDrawing = false;
  let isOutdated = false;
  let stopFetching = () => {};

  function render(): HTMLElement {
    // The preview finds an id only as it is written in the list, so there is one for each way
    const listed = attachments.flatMap(attachment =>
      [attachment.id, ...written.get(plain(attachment.id)) ?? []].map(id => ({ ...attachment, id })));
    const element = document.createElement('div');
    element.innerHTML = renderMarkdown(content, {
      attachments: listed,
      openLinksInNewTab: false,
      hljs,
      loadingText: $_('editor.status.loading'),
      notes: get(notes),
    });
    for (const link of element.querySelectorAll('a')) {
      link.removeAttribute('href');
      link.classList.remove('cursor-pointer');
    }
    // Of other files, which can't be opened from here
    for (const card of element.querySelectorAll<HTMLElement>('.attachment-download')) card.style.pointerEvents = 'none';
    return element;
  }

  /** The files that the preview would show as pictures, found as it finds them */
  async function picturesIn(element: HTMLElement): Promise<Attachment[]> {
    const key = keyManager.getMasterKey()?.key;
    const wanted = new Set<Attachment>();
    for (const img of element.querySelectorAll('img')) {
      const data = img.getAttribute('data-attachment-id');
      const filename = img.getAttribute('data-attachment-filename');
      const attachment = data ? attachments.find(each => each.data === data)
        : filename && key ? await findAttachmentByFilename(attachments, filename, key)
        : null;
      if (attachment?.mimeType.startsWith('image/')) wanted.add(attachment);
    }
    return [...wanted];
  }

  const letGo = (urls: Set<string>) => urls.forEach(url => URL.revokeObjectURL(url));

  /**
   * Draw it all anew, as the preview gives up on a picture that it once failed to load. What
   * is there stays until the new one is ready. If a file arrives meanwhile, once more.
   */
  async function draw() {
    isOutdated = true;
    if (isDrawing) return;
    isDrawing = true;
    while (isOutdated && !isGone) {
      isOutdated = false;
      const element = render();
      const urls = new Set<string>();
      if (!host.hasChildNodes()) host.append(element);
      try {
        await resolveAttachmentPreviews({ container: element, attachments, blobUrls: urls });
      } catch (error) {
        console.error('[VersionMarkdownView] Failed to show the pictures:', error);
      }
      if (isGone) {
        letGo(urls);
        return;
      }
      host.replaceChildren(element);
      letGo(blobUrls);
      blobUrls = urls;
    }
    isDrawing = false;
  }

  /** As the note's preview has it: highlighted, once the highlighter is loaded */
  async function loadHighlighter() {
    try {
      const { getHljsInstance, preloadLanguages } = await import('../utils/syntaxHighlighter');
      await preloadLanguages((get(settings).enabledSyntaxLanguages ?? []).filter(language => language !== 'calc'));
      hljs = getHljsInstance();
      if (!isGone) void draw();
    } catch (error) {
      console.error('[VersionMarkdownView] Failed to load the syntax highlighter:', error);
    }
  }

  onMount(() => {
    void draw();
    if (/```|~~~|^(?: {4}|\t)/m.test(content)) void loadHighlighter();
    void picturesIn(render()).then(pictures => {
      if (isGone) return;
      stopFetching = fetchPictures(pictures, session, (id, state) => {
        const hasArrived = state === 'here' && states.get(id) === 'fetching';
        states = new Map(states).set(id, state);
        if (hasArrived) void draw();
      });
    });
  });

  onDestroy(() => {
    isGone = true;
    stopFetching();
    letGo(blobUrls);
  });
</script>

<VersionPicturesStatus states={[...states.values()]} />
<!-- Filled by `draw`, with what the preview's sanitiser let through -->
<div bind:this={host} class="prose max-w-none dark:prose-invert" data-testid="version-markdown"></div>
