<script lang="ts">
  /** What the synced account needs from the person, at the top of the app */
  import { topCard } from '../../services/accountScreens';
  import AccountCard from './AccountCard.svelte';
</script>

<div role="status">
  {#if $topCard}<AccountCard card={$topCard} isBanner />{/if}
</div>
