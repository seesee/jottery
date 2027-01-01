<script lang="ts">
  /** A password to type, and what was wrong with the last one. Enter goes on */
  import { onMount } from 'svelte';
  import PasswordInput from '../PasswordInput.svelte';

  export let label: string;
  export let value = '';
  export let problem: string | undefined = undefined;
  export let disabled = false;
  export let takesFocus = true;
  export let autocomplete: HTMLInputElement['autocomplete'] = 'current-password';
  export let onEnter: () => void = () => {};

  const id = `password-${crypto.randomUUID()}`;
  let input: PasswordInput;
  // After the dialogue has given the focus to its title, and without scrolling past what it says
  onMount(() => { if (takesFocus) requestAnimationFrame(() => requestAnimationFrame(() => input?.focus({ preventScroll: true }))); });
</script>

<div>
  <label for={id} class="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-1">{label}</label>
  <PasswordInput
    {id}
    {disabled}
    bind:this={input}
    bind:value
    {autocomplete}
    on:keydown={event => { if (event.detail.key === 'Enter' && !event.detail.repeat && value && !disabled) onEnter(); }}
    className="w-full px-3 py-2.5 min-h-11 border border-gray-300 dark:border-gray-600 rounded-md bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-blue-500"
  />
  <p class="text-sm text-red-700 dark:text-red-300 mt-1 empty:hidden" role="alert">{problem ?? ''}</p>
</div>
