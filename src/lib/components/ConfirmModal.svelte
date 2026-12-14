<script lang="ts">
  import { _ } from 'svelte-i18n';
  import { modal, createBackdropHandler } from '../actions';

  export let show: boolean = false;
  // Left out, these read Confirm and Cancel in the user's language
  export let title: string | undefined = undefined;
  export let message: string;
  export let confirmText: string | undefined = undefined;
  export let cancelText: string | undefined = undefined;
  export let confirmClass: string = 'bg-red-600 hover:bg-red-700';
  export let requireTextMatch: string | null = null; // e.g., "DELETE"
  export let onConfirm: () => void;
  export let onCancel: () => void;

  let inputValue = '';

  $: canConfirm = requireTextMatch ? inputValue === requireTextMatch : true;

  function handleConfirm() {
    if (canConfirm) {
      inputValue = '';
      onConfirm();
    }
  }

  function handleCancel() {
    inputValue = '';
    onCancel();
  }

  // Only the text field confirms on Enter. A focused button already acts on Enter by
  // itself, and Cancel has focus when this opens, so handling it any higher up would
  // make Enter on Cancel confirm.
  function handleInputKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && canConfirm) {
      handleConfirm();
    }
  }

  $: backdropHandler = createBackdropHandler(handleCancel);
</script>

{#if show}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4"
    on:click={backdropHandler}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    use:modal={{ onEscape: handleCancel }}
  >
    <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl max-w-md w-full">
      <!-- Header -->
      <div class="border-b border-gray-200 dark:border-gray-700 p-4">
        <h2 class="text-xl font-bold text-gray-900 dark:text-white">{title ?? $_('common.confirm')}</h2>
      </div>

      <!-- Content -->
      <div class="p-6">
        <p class="text-gray-700 dark:text-gray-300 whitespace-pre-line">
          {message}
        </p>

        {#if requireTextMatch}
          <div class="mt-4">
            <label for="confirm-input" class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
              {@html $_('confirm.requireText', { values: { text: requireTextMatch } })}
            </label>
            <input
              id="confirm-input"
              type="text"
              bind:value={inputValue}
              on:keydown={handleInputKeydown}
              placeholder={requireTextMatch}
              class="w-full px-3 py-2.5 min-h-11 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-red-500"
            />
          </div>
        {/if}
      </div>

      <!-- Footer -->
      <div class="border-t border-gray-200 dark:border-gray-700 p-4 flex justify-end gap-3">
        <button
          on:click={handleCancel}
          class="px-4 py-2.5 min-h-11 text-gray-700 dark:text-gray-300 active:bg-gray-100 dark:active:bg-gray-700 rounded-md transition-colors"
        >
          {cancelText ?? $_('common.cancel')}
        </button>
        <button
          on:click={handleConfirm}
          disabled={!canConfirm}
          class="{confirmClass.replace('hover:', 'active:')} px-4 py-2.5 min-h-11 text-white font-medium rounded-md transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {confirmText ?? $_('common.confirm')}
        </button>
      </div>
    </div>
  </div>
{/if}
