<script lang="ts">
  /** Everything there is to say about the synced account. Nothing with a server that doesn't offer the new kind of sync */
  import { settingsCards } from '../../services/accountScreens';
  import AccountCard from '../account/AccountCard.svelte';
</script>

{#each $settingsCards as card (card.id)}
  <AccountCard {card} />
{/each}
