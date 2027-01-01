/**
 * What a move has done so far: a row for every item and file that it has read, in the store that has
 * its key too. They are its only word for what the new copy has to hold, so each is there before
 * what it names is sent, and the cursor only moves on in the transaction that says what became of a
 * whole page.
 *
 * Nothing but that store is opened here, so no save of the person's ever waits for a move.
 */

import type { IDBPTransaction } from 'idb';
import type { MoveItem, MoveRecord, SealedKind } from '../types';
import { decryptJSON, encryptJSON } from './crypto';
import { readTogether, STORES, writeTogether, type JotteryDB } from './db';
import { requireMasterKey } from './keyManager';
import type { About } from './sealedMoveSource';
import { SyncStopped } from './sealedRun';
import { keysUnder, moveIn, moveItemKey, putMoveIn } from './syncRepository';

/** `kind:id`, or `file:id`. What the person agrees to leave behind is named by these */
export type RowName = string;
/** No kind has a colon in it */
export const rowName = (kind: string, id: string): RowName => `${kind}:${id}`;
const PREFIX = 'item:';
const keyOf = (name: RowName) => moveItemKey(...partsOf(name));

export function partsOf(name: RowName): [kind: SealedKind | 'file', id: string] {
  const at = name.indexOf(':');
  return [name.slice(0, at) as SealedKind | 'file', name.slice(at + 1)];
}

type RowTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_move'], 'readwrite'>, 'objectStore'>;

/** Store something of the move that has this key. Another one, or none, means that this device has left the account since */
export function storeRows(wrappedPendingKey: string, write: (tx: RowTransaction, record: MoveRecord) => Promise<void>): Promise<void> {
  return writeTogether([STORES.SEALED_MOVE], async tx => {
    const record = await moveIn(tx);
    if (record?.wrappedPendingKey !== wrappedPendingKey) throw new SyncStopped('left');
    await write(tx, record);
  });
}

export async function putRow(tx: RowTransaction, name: RowName, row: MoveItem): Promise<void> {
  await tx.objectStore(STORES.SEALED_MOVE).put(row, keyOf(name));
}

/** Put what a page names into the record, where it isn't yet */
export function nameRows(wrappedPendingKey: string, names: ReadonlyMap<RowName, MoveItem>): Promise<void> {
  return storeRows(wrappedPendingKey, async tx => {
    for (const [name, row] of names) await putRow(tx, name, row);
  });
}

/** What became of a page, and where the next one starts */
export function settleRows(wrappedPendingKey: string, rows: ReadonlyMap<RowName, MoveItem>, cursor?: string): Promise<void> {
  return storeRows(wrappedPendingKey, async (tx, record) => {
    for (const [name, row] of rows) await putRow(tx, name, row);
    if (cursor !== undefined) await putMoveIn(tx, { ...record, cursor });
  });
}

export function readRows(names: Iterable<RowName>): Promise<Map<RowName, MoveItem>> {
  return readTogether([STORES.SEALED_MOVE], async tx => {
    const store = tx.objectStore(STORES.SEALED_MOVE);
    const list = [...new Set(names)];
    const rows = await Promise.all(list.map(name => store.get(keyOf(name)))) as (MoveItem | undefined)[];
    return new Map(list.flatMap((name, index) => rows[index] ? [[name, rows[index]] as const] : []));
  });
}

/** Every row. They are small, and say nothing of what an item holds */
export function readAllRows(): Promise<Map<RowName, MoveItem>> {
  return readTogether([STORES.SEALED_MOVE], async tx => {
    const store = tx.objectStore(STORES.SEALED_MOVE);
    const [keys, rows] = await Promise.all([store.getAllKeys(keysUnder(PREFIX)), store.getAll(keysUnder(PREFIX))]);
    return new Map(keys.map((key, index) => [String(key).slice(PREFIX.length), rows[index] as MoveItem]));
  });
}

/** A title is the person's own text */
export const aboutRow = async (about: About): Promise<string | undefined> =>
  Object.keys(about).length === 0 ? undefined : JSON.stringify(await encryptJSON(about, requireMasterKey()));

export async function openAbout({ about }: MoveItem): Promise<About> {
  if (!about) return {};
  return decryptJSON<About>(JSON.parse(about), requireMasterKey()).catch(() => ({}));
}

/** Forget a move with its key. Only once the vault was read, and doesn't name that key */
export function discardMove(wrappedPendingKey: string): Promise<void> {
  return writeTogether([STORES.SEALED_MOVE], async tx => {
    if ((await moveIn(tx))?.wrappedPendingKey === wrappedPendingKey) await tx.objectStore(STORES.SEALED_MOVE).clear();
  });
}
