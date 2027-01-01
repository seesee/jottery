<script lang="ts">
  export let tone: 'plain' | 'main' | 'danger' = 'plain';
  export let disabled = false;
  export let onClick: () => void;

  // What a step puts where the last button was isn't meant by a second tap or a held-down key
  const press = (event: MouseEvent) => { if (event.detail <= 1) onClick(); };
  const ignoreHeldKey = (event: KeyboardEvent) => { if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault(); };

  const LOOKS = {
    plain: 'border border-gray-300 dark:border-gray-600 text-gray-700 dark:text-gray-200 hover:bg-gray-100 dark:hover:bg-gray-700',
    main: 'bg-blue-600 hover:bg-blue-700 text-white font-medium',
    danger: 'bg-red-600 hover:bg-red-700 text-white font-medium',
  };
</script>

<button
  type="button"
  {disabled}
  on:click={press}
  on:keydown={ignoreHeldKey}
  class="px-4 py-2.5 min-h-11 rounded-md transition-colors disabled:opacity-50 disabled:cursor-not-allowed focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-gray-800 {LOOKS[tone]}"
>
  <slot />
</button>
