<script lang="ts">
  /** The frame of the dialogues about the synced account: a title, what they say, and buttons, the safe one first */
  import { tick } from 'svelte';
  import { modal, createBackdropHandler } from '../../actions';

  export let title: string;
  /** What closing it means, by Escape, the backdrop or a button. Nothing is ever lost by it */
  export let onClose: () => void;
  /** While a step begins that closing wouldn't stop, nothing closes it, or that would go on behind it */
  export let isBusy = false;

  /** Changes with what is asked, if the title doesn't */
  export let step: unknown = undefined;

  const id = `account-dialog-${crypto.randomUUID()}`;
  let heading: HTMLElement;
  let frame: HTMLElement;

  // A step that replaces another takes the focused button with it, and its title is read out
  async function keepFocus(..._step: unknown[]) {
    await tick();
    if (frame && !frame.contains(document.activeElement)) heading?.focus();
  }
  $: if (frame) keepFocus(title, step);

  /** It starts at the top, and not on a button that Enter would press. A password field takes the focus by itself */
  const initialFocus = () => heading;

  function close() {
    if (!isBusy) onClose();
  }
  // The second tap on the button that opened it lands beside it
  const tappedBeside = createBackdropHandler(close);
</script>

<!-- svelte-ignore a11y_click_events_have_key_events -->
<div
  class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4"
  on:click={event => { if (event.detail <= 1) tappedBeside(event); }}
  role="dialog"
  aria-modal="true"
  aria-labelledby={id}
  tabindex="-1"
  use:modal={{ onEscape: close, initialFocus }}
>
  <!-- All of it scrolls: with large text, a title and buttons that stay would leave no room between them -->
  <div bind:this={frame} class="bg-white dark:bg-gray-800 rounded-lg shadow-xl max-w-lg w-full max-h-full overflow-y-auto [overflow-wrap:anywhere]" data-testid="account-dialog">
    <div class="border-b border-gray-200 dark:border-gray-700 p-4">
      <h2 {id} bind:this={heading} tabindex="-1" class="text-xl font-bold text-gray-900 dark:text-white focus:outline-none">{title}</h2>
    </div>
    <div class="p-4 tablet:p-6 space-y-4 text-gray-700 dark:text-gray-300">
      <slot />
    </div>
    <div class="border-t border-gray-200 dark:border-gray-700 p-4 flex flex-wrap justify-end gap-3">
      <slot name="buttons" />
    </div>
  </div>
</div>
