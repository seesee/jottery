<script lang="ts">
  /** The dialogue about the account that is open, one at a time */
  import { accountDialog } from '../../services/accountScreens';
  import CarryOnDialog from './CarryOnDialog.svelte';
  import MoveDialog from './MoveDialog.svelte';
  import PasswordDialog from './PasswordDialog.svelte';
  import ReplaceKeyDialog from './ReplaceKeyDialog.svelte';
  import UpgradeDialog from './UpgradeDialog.svelte';
  import UploadDialog from './UploadDialog.svelte';
</script>

{#if $accountDialog === 'upgrade'}<UpgradeDialog />
{:else if $accountDialog === 'carryOn'}<CarryOnDialog />
{:else if $accountDialog === 'move'}<MoveDialog />
{:else if $accountDialog === 'password'}<PasswordDialog />
{:else if $accountDialog === 'samePassword'}<PasswordDialog isIn />
{:else if $accountDialog === 'upload'}<UploadDialog />
{:else if $accountDialog === 'replaceKey'}<ReplaceKeyDialog />
{/if}
