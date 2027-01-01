/**
 * What Vault Health shows of a sealed account, and its buttons: items that couldn't be verified,
 * those that the server doesn't take, and notes that it lost.
 */

import { derived, type Readable } from 'svelte/store';
import { notes } from '../stores/appStore';
import { reloadVault } from '../stores/storeHelpers';
import type { HeldBackItem, UnverifiedItem } from '../types';
import { getNoteTitle } from '../utils/noteTitle';
import { canReplace, fetchAgain, fetchFileAgain, replaceWithOwn } from './sealedRepair';
import { syncService } from './syncService';
import { heldText, shownName, unverifiedText } from './syncTexts';
import { loadSealedProblems, lostNotes, sealedProblems } from './vaultHealthService';

export interface HealthRow<Item> {
  item: Item;
  /** Of the note that it is, or is a version of, if this device can show that */
  title?: string;
  noteId?: string;
  reason: string;
  canReplace: boolean;
}

export interface SealedHealth {
  unverified: HealthRow<UnverifiedItem>[];
  /** By reason, as one reason often holds back many */
  held: { reason: string; rows: HealthRow<HeldBackItem>[] }[];
  lost: { id: string; title?: string }[];
  more: number;
}

export const sealedHealth: Readable<SealedHealth> = derived([sealedProblems, lostNotes, notes], ([{ unverified, heldBack, more = 0 }, lost, all]) => {
  const titles = new Map(all.map(({ id, content, tags }) => [id, shownName(getNoteTitle({ content, tags }))]));
  const rowOf = <Item extends UnverifiedItem | HeldBackItem>(item: Item, reason: string): HealthRow<Item> => {
    const about = item.kind === 'note' ? item.id : 'noteId' in item ? item.noteId : undefined;
    const title = about === undefined ? undefined : titles.get(about);
    return { item, reason, canReplace: 'rev' in item && canReplace(item as UnverifiedItem), ...(title !== undefined && { title, noteId: about }) };
  };
  const held = new Map<string, HealthRow<HeldBackItem>[]>();
  for (const item of heldBack) {
    const reason = heldText(item);
    held.set(reason, [...held.get(reason) ?? [], rowOf(item, reason)]);
  }
  return {
    // One that this device's copy is about to replace is settled, until a sync says otherwise
    unverified: unverified.filter(({ isReplaced }) => !isReplaced).map(item => rowOf(item, unverifiedText(item))),
    held: [...held].map(([reason, rows]) => ({ reason, rows })),
    lost: lost.map(id => ({ id, ...(titles.has(id) && { title: titles.get(id) }) })),
    more,
  };
});

/** Notes whose changes stay here, as what the server has under their name can't be verified */
export const unsentNotes: Readable<ReadonlySet<string>> = derived(sealedProblems, ({ unverified }) =>
  new Set(unverified.filter(({ kind, isReplaced }) => kind === 'note' && !isReplaced).map(({ id }) => id)));

/** The key of what to say about it */
export async function fetchItemAgain({ kind, id }: UnverifiedItem): Promise<string> {
  const { result, outcome } = kind === 'file' ? { result: await fetchFileAgain(id), outcome: undefined } : await fetchAgain(kind, id);
  if (outcome) await syncService.showOutcome(outcome);
  else await loadSealedProblems();
  if (result === 'repaired') await reloadVault();
  return `accountSync.health.${{ repaired: 'fetched', 'not-on-server': 'notOnServer', failed: 'notFetched' }[result]}`;
}

export async function replaceItem(item: UnverifiedItem): Promise<string> {
  const isReplaced = await replaceWithOwn(item);
  await loadSealedProblems();
  if (!isReplaced) return 'accountSync.health.noCopy';
  syncService.triggerBackgroundSync();
  return 'accountSync.health.replaced';
}
