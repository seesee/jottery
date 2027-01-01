<script lang="ts">
  import type { Readable } from 'svelte/store';
  /** As the person's language and time zone have it */
  export let date: Readable<string>;
</script>

{$date}
