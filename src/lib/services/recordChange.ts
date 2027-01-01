/**
 * The one place where a change to a note or a saved search is recorded, so that a sync can
 * tell. The test beside it fails if something else writes one.
 *
 * Until this device joins a sealed account, a change records what it always did, hash for
 * hash. Once it has joined, every state of an item has a random token instead: a change to
 * any field of its sealed body (docs/sealed-body-fixture.json) makes a new one, on top of
 * the item's chain (docs/sealed-chain-fixture.json), and a change to none writes nothing.
 *
 * A change has two halves, as an IndexedDB transaction can't wait for any crypto.
 * `prepareChange` looks at what it alters, and `recordChange` stores it in the caller's
 * transaction. In between, `readAgain` makes sure that nothing has moved, nor joined or left.
 */

import type { IDBPTransaction } from 'idb';
import type { Attachment, ConflictData, DeletionRecord, Note, NoteSyncMetadata, NoteVersion, SavedSearch } from '../types';
import { ApplicationLockedError, NoteUnreadableError } from '../errors';
import { rewriteAttachmentReferences } from '../utils/attachmentMarkdown';
import { asTimestampString } from '../utils/timestamps';
import { attachmentRepository } from './attachmentRepository';
import { apartFrom, extendChain, placeOn, repairChain, type Revision } from './chain';
import { applyContentHash, cryptoService, decryptJSON, updateHashChain } from './crypto';
import { getDB, STORES, writeTogether, type JotteryDB } from './db';
import { keyManager } from './keyManager';
import { isSameSave, isSameValue, stampChange } from './noteRepository';
import { legacyDate } from './sealedBody';
import { deriveSyncKeys, legacyToken, newToken } from './sealedFormat';
import { acceptedTokenOf, deviceIn, isChanged, isInConflict, isJoinedIn, syncRepository } from './syncRepository';
import { deleteVersionsIn, isKeyedByNumber, versionRepository } from './versionRepository';

type ChangeStore = 'notes' | 'note_versions' | 'saved_searches' | 'sync_metadata' | 'sealed_sync' | 'deletions';
export type ChangeTransaction = Pick<IDBPTransaction<JotteryDB, ChangeStore[], 'readwrite'>, 'objectStore'>;

/** What a transaction that changes a note needs */
export const NOTE_CHANGE_STORES: Array<'notes' | 'note_versions' | 'sync_metadata' | 'sealed_sync'> = [
  STORES.NOTES, STORES.NOTE_VERSIONS, STORES.SYNC_METADATA, STORES.SEALED_SYNC,
];

/** And one that makes one */
export const NEW_NOTE_STORES: Array<'notes' | 'deletions' | 'sealed_sync'> = [STORES.NOTES, STORES.DELETIONS, STORES.SEALED_SYNC];

// ---------------------------------------------------------------- What counts as a change

type Comparison = (before: unknown, after: unknown) => boolean | Promise<boolean>;

const same: Comparison = (before, after) => isSameValue(before ?? null, after ?? null);
const sameFlag: Comparison = (before, after) => !!before === !!after;
/** An empty name isn't written into a body */
const sameName: Comparison = (before, after) => isSameValue(before || null, after || null);

async function decrypted(stored: unknown): Promise<string> {
  const key = keyManager.getMasterKey()?.key;
  if (!key) throw new Error('Locked');
  return cryptoService.decryptText(JSON.parse(stored as string), key);
}

/** Encrypting a text again gives another ciphertext. What can't be read is taken as different */
const sameEncrypted: Comparison = async (before, after) => {
  if (same(before, after)) return true;
  if (!before || !after) return false;
  try {
    return await decrypted(before) === await decrypted(after);
  } catch {
    return false;
  }
};

/** Tags are stored as one list, or by older clients each by itself */
const sameTags: Comparison = async (before, after) => {
  const [was, is] = [before, after].map(tags => (tags ?? []) as string[]);
  if (same(was, is)) return true;
  const key = keyManager.getMasterKey()?.key;
  if (!key) return false;
  const read = async (tags: string[]) => (await Promise.all(tags.map(tag => decryptJSON<unknown>(JSON.parse(tag), key)))).flat();
  try {
    return same(await read(was), await read(is));
  } catch {
    return false;
  }
};

const everyAttachment = (compare: (was: Attachment, is: Attachment) => Promise<boolean>): Comparison => async (before, after) => {
  const [was, is] = [before, after].map(attachments => (attachments ?? []) as Attachment[]);
  if (was.length !== is.length) return false;
  for (const [index, a] of was.entries()) {
    if (!(await compare(a, is[index]))) return false;
  }
  return true;
};

const sameDescription = async (a: Attachment, b: Attachment) =>
  a.mimeType === b.mimeType && a.size === b.size
  && await sameEncrypted(a.filename, b.filename) && await sameEncrypted(a.extra, b.extra);

const sameAttachments = everyAttachment(async (a, b) => a.id === b.id && await sameDescription(a, b));

// The fields of the bodies in sealedBody.ts, apart from what says which state it is and when it was
// made. showPreview isn't among them: each device has its own
const NOTE_FIELDS = {
  createdAt: same,
  content: sameEncrypted,
  tags: sameTags,
  attachments: sameAttachments,
  pinned: sameFlag,
  archived: sameFlag,
  archivedAt: same,
  locked: sameFlag,
  lockedAt: same,
  deleted: sameFlag,
  deletedAt: same,
  wordWrap: same,
  syntaxLanguage: sameName,
  color: sameName,
  extra: sameEncrypted,
} satisfies Partial<Record<keyof Note, Comparison>>;

const SEARCH_FIELDS = {
  name: sameEncrypted,
  query: sameEncrypted,
  order: same,
  createdAt: same,
  deleted: sameFlag,
  deletedAt: same,
  extra: sameEncrypted,
} satisfies Partial<Record<keyof SavedSearch, Comparison>>;

async function changedFields<Item extends object>(fields: Partial<Record<keyof Item, Comparison>>, before: Item, after: Item): Promise<string[]> {
  const changed: string[] = [];
  for (const [field, compare] of Object.entries(fields) as [keyof Item & string, Comparison][]) {
    if (!(await compare(before[field], after[field]))) changed.push(field);
  }
  return changed;
}

// ---------------------------------------------------------------- What history has of a note

type Kept = Pick<NoteVersion, 'content' | 'tags' | 'attachments' | 'wordWrap' | 'syntaxLanguage' | 'color' | 'extra'>;

/** What a version holds of a note, but for its text and files. A preview isn't among it: each device has its own */
const KEPT_FIELDS = {
  tags: sameTags,
  // Old notes can lack it, and then it is on
  wordWrap: (before, after) => (before ?? true) === (after ?? true),
  syntaxLanguage: sameName,
  color: sameName,
  extra: sameEncrypted,
} satisfies Partial<Record<keyof Kept, Comparison>>;

/** The bytes of a file on this device, or null if it isn't here or can't be read */
async function bytesOf({ data }: Attachment): Promise<Uint8Array | null> {
  const key = keyManager.getMasterKey()?.key;
  const blob = await attachmentRepository.getBlob(data);
  if (!key || !blob) return null;
  try {
    return new Uint8Array(await cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(blob)), key));
  } catch {
    return null;
  }
}

const sameFiles = everyAttachment(async (a, b) => {
  if (a.data === b.data) return true;
  const [was, is] = [await bytesOf(a), await bytesOf(b)];
  return !!was && !!is && was.length === is.length && was.every((byte, index) => byte === is[index]);
});

/**
 * Whether two states of a note are the same to its history. An import gives every file an id
 * of its own, in the text as well, so files are compared by what they hold.
 */
async function holdsSame(one: Kept, other: Kept): Promise<boolean> {
  if ((await changedFields<Kept>(KEPT_FIELDS, one, other)).length > 0) return false;
  if (await sameAttachments(one.attachments, other.attachments)) return sameEncrypted(one.content, other.content);
  if (!(await everyAttachment(sameDescription)(one.attachments, other.attachments))) return false;

  const ids = new Map(one.attachments.map(({ id }, index) => [id, other.attachments[index].id]));
  try {
    if (rewriteAttachmentReferences(await decrypted(one.content), ids) !== await decrypted(other.content)) return false;
  } catch {
    return false;
  }
  return sameFiles(one.attachments, other.attachments);
}

/** What `keepReplaced` is to do, looked up beforehand as a transaction can't wait for any crypto */
interface Replacing {
  /** The versions that the note was compared with */
  versionKeys: string[];
  /** Whether anything that history keeps is to be another */
  isReplaced: boolean;
  /** Whether history has what is replaced already */
  isHeld: boolean;
  /** Whether history has what takes its place */
  isUpdatedHeld: boolean;
}

/**
 * @param updated - What takes the note's place
 * @throws NoteUnreadableError if the note's text can't be read, as nothing would be left of it
 */
export async function prepareReplacing(read: Note, updated: Note): Promise<Replacing> {
  try {
    await decrypted(read.content);
  } catch (error) {
    // Locked, nothing can be read, which says nothing about the note
    if (!keyManager.getMasterKey()) throw new ApplicationLockedError();
    throw new NoteUnreadableError(read.id, error instanceof Error ? error : undefined);
  }

  const versions = await versionRepository.getVersionsForNote(read.id);
  const isReplaced = !(await holdsSame(read, updated));
  let isHeld = false;
  let isUpdatedHeld = false;
  for (const version of isReplaced ? versions : []) {
    isHeld ||= await holdsSame(read, version);
    isUpdatedHeld ||= await holdsSame(updated, version);
  }
  // Locked meanwhile, some of it may have been taken for different
  if (!keyManager.getMasterKey()) throw new ApplicationLockedError();
  return { versionKeys: versions.map(({ versionKey }) => versionKey), isReplaced, isHeld, isUpdatedHeld };
}

/**
 * Put a note into its history before something takes its place, unless history has it. Moves
 * `updated` on to a number of its own then.
 * @param current - What `readAgain` gave, as it goes into history
 * @returns Whether that could be told: false if there are other versions now
 */
export async function keepReplaced(
  tx: ChangeTransaction,
  current: Note,
  updated: Note,
  { versionKeys, isReplaced, isHeld }: Replacing,
  joined: boolean
): Promise<boolean> {
  const versions = tx.objectStore(STORES.NOTE_VERSIONS);
  const existing = await versions.index('noteId').getAll(current.id);
  if (existing.length !== versionKeys.length || !existing.every(({ versionKey }) => versionKeys.includes(versionKey))) return false;
  if (!isReplaced) return true;

  const { version, noteVersion } = versionRepository.buildSnapshot(
    current, { syncedAt: new Date().toISOString(), reason: 'manual-sync', joined, hasOwnId: true }, existing, isHeld
  );
  if (version) await versions.add(version);
  updated.version = noteVersion;
  return true;
}

/**
 * Put what took a note's place into its history as well, unless that has it, in the same
 * transaction.
 *
 * Not joined, a version goes to the other devices if its key is made from its number, but that can
 * be the number of another device's, and then only one of them gets there. So it gets one only
 * if the note's history has no version with a number for its key, and an id otherwise.
 * @param note - As it is stored now, with its hash or token
 * @returns The note with the version's number
 */
export async function keepImported(tx: ChangeTransaction, note: Note, { isReplaced, isUpdatedHeld }: Replacing, joined: boolean): Promise<Note> {
  if (!isReplaced || isUpdatedHeld) return note;

  const versions = tx.objectStore(STORES.NOTE_VERSIONS);
  const existing = await versions.index('noteId').getAll(note.id);
  const hasOwnId = existing.some(isKeyedByNumber);
  const { version } = versionRepository.buildSnapshot(
    note, { syncedAt: new Date().toISOString(), reason: 'manual-sync', joined, hasOwnId }, existing, false
  );
  if (!version) return note;

  const kept: Note = { ...note, version: version.version };
  await versions.add(version);
  await tx.objectStore(STORES.NOTES).put(kept);
  return kept;
}

// ---------------------------------------------------------------- Preparing a change

export interface PreparedChange {
  /** Whether this device had joined when it was prepared */
  joined: boolean;
  /** Whether there is anything to send. Until joining, every save counts */
  isChange: boolean;
  /** Whether putting the note in the bin is all it does. Only once joined */
  isBinning: boolean;
  /** Not joined: the hash of the note as changed, if the change is one that moves it */
  contentHash?: string;
  /** Joined: the new token, and the one the item has now */
  token: string;
  ownToken?: string;
}

/**
 * The token of an item as it is. One from before there were hashes gets the one that every
 * device makes for it, from the date on it, for which the vault has to be unlocked.
 */
export async function ownTokenOf(kind: 'note' | 'search', item: Pick<Note, 'id' | 'contentHash' | 'modifiedAt'>): Promise<string | undefined> {
  if (item.contentHash) return item.contentHash;
  const syncKey = await syncRepository.getSyncKey();
  // Without a key this device has just left, which the transaction will find too
  return syncKey ? legacyToken(await deriveSyncKeys(syncKey), kind, item.id, legacyDate(asTimestampString(item.modifiedAt))) : undefined;
}

/**
 * @param joined - What `isJoined` said before `edited` was made
 * @param rehash - Not joined: false for a change that the content hash doesn't cover
 */
export async function prepareChange(
  read: Note,
  edited: Note,
  { joined, rehash = true }: { joined: boolean; rehash?: boolean }
): Promise<PreparedChange> {
  if (!joined) {
    const contentHash = rehash ? await cryptoService.computeContentHash(edited) : undefined;
    return { joined, isChange: true, isBinning: false, contentHash, token: '' };
  }
  const changed = await changedFields(NOTE_FIELDS, read, edited);
  return {
    joined,
    isChange: changed.length > 0,
    isBinning: !read.deleted && edited.deleted && changed.every(field => field === 'deleted' || field === 'deletedAt'),
    token: newToken(),
    ownToken: await ownTokenOf('note', read),
  };
}

/** A change that isn't compared with what was there, such as a deletion */
async function prepareAnyway(kind: 'note' | 'search', read: Note | SavedSearch | undefined, joined: boolean): Promise<PreparedChange> {
  const ownToken = joined && read ? await ownTokenOf(kind, read) : undefined;
  return { ...changeAnyway(ownToken), joined };
}

/** The same in a joined device, by the token that the item is known to have */
export const changeAnyway = (ownToken: string | null | undefined): PreparedChange =>
  ({ joined: true, isChange: true, isBinning: false, token: newToken(), ownToken: ownToken ?? undefined });

/** A note as it goes into its history: with the token that a joined device knows it by */
export function forHistory(note: Note, { ownToken }: Pick<PreparedChange, 'ownToken'>): Note {
  return ownToken ? { ...note, contentHash: ownToken } : note;
}

/**
 * The note as it is now, if a change prepared from an earlier reading of it still holds.
 * Null if it was saved or deleted since, or if this device has joined or left.
 */
export async function readAgain(tx: ChangeTransaction, read: Note, { joined }: Pick<PreparedChange, 'joined'>): Promise<Note | null> {
  if (await isJoinedIn(tx) !== joined) return null;
  const current = await tx.objectStore(STORES.NOTES).get(read.id);
  if (!current || !isSameSave(current, read)) return null;
  // A bin or a flag needn't show in the hash of a note from before joining
  const fields = Object.keys(NOTE_FIELDS) as (keyof Note)[];
  return joined && !fields.every(field => isSameValue(current[field], read[field])) ? null : current;
}

// ---------------------------------------------------------------- Recording it

/**
 * The new state of an item in a joined device: its token and chain, and that it is to be sent.
 * While a note waits in a conflict, the other side's token stays out of both.
 * @param settled - The conflict that this ends, whose other side it is then built on
 */
export function revise(
  current: Note | SavedSearch,
  { token, ownToken }: PreparedChange,
  syncState?: NoteSyncMetadata,
  settled?: ConflictData
): Revision & Pick<Note, 'serverHash' | 'needsSync' | 'lackedToken'> {
  const item = { ...current, contentHash: ownToken };
  const acceptedToken = acceptedTokenOf(item, syncState);
  const otherSide = isInConflict(syncState) ? syncState?.conflictData : undefined;
  const revision = settled
    ? placeOn({ ...item, acceptedToken }, repairChain({ contentHash: settled.serverContentHash, hashChain: settled.serverHashChain }), token)
    : otherSide && apartFrom(item, { contentHash: otherSide.serverContentHash, hashChain: otherSide.serverHashChain }, token)
      || extendChain({ ...item, acceptedToken }, token);
  // Settled, it is built on the server's side, which has to stay in the chain from then on.
  // No server has the other side if that is a copy which this device had stored
  const isOnServers = settled && settled.serverAcceptedHash === undefined;
  return { ...revision, serverHash: (isOnServers && revision.parentHash) || acceptedToken || undefined, needsSync: true, lackedToken: undefined };
}

const syncStateOf = async (tx: ChangeTransaction, id: string) =>
  await tx.objectStore(STORES.SYNC_METADATA).get(`note:${id}`) as NoteSyncMetadata | undefined;

/**
 * Store a change to a note.
 * @param current - What `readAgain` gave
 * @param updated - The same with the change made. This finishes it
 * @param dated - When it was modified, if not now
 * @returns The note as it is stored then
 */
export async function recordChange(
  tx: ChangeTransaction,
  current: Note,
  updated: Note,
  prepared: PreparedChange,
  dated?: string
): Promise<Note> {
  if (!prepared.joined) {
    if (prepared.contentHash !== undefined) applyContentHash(updated, prepared.contentHash);
    stampChange(updated);
    clearSealedMarks(updated);
  } else if (prepared.isChange) {
    const syncState = await syncStateOf(tx, current.id);
    Object.assign(updated, revise(current, prepared, syncState), { onlyBinned: false });
    if (prepared.isBinning && !isChanged(current, syncState)) Object.assign(updated, { onlyBinned: true, lackedToken: current.lackedToken });
    updated.modifiedAt = dated ?? new Date().toISOString();
  } else if (updated.showPreview !== current.showPreview) {
    updated = { ...current, showPreview: updated.showPreview };
  } else {
    return current;
  }

  await tx.objectStore(STORES.NOTES).put(updated);
  return updated;
}

/**
 * Not joined: end what was marked when this device was. With `onlyBinned` a deletion made
 * elsewhere would take a change along, as with `lackedToken`, and with `deletionHeld` it would be ignored.
 */
function clearSealedMarks(note: Note): void {
  if (note.onlyBinned) note.onlyBinned = false;
  if (note.lackedToken) note.lackedToken = undefined;
  if (note.deletionHeld && !note.deleted) note.deletionHeld = undefined;
}

/**
 * Store what the settling of a conflict made of a note. Not joined, that is stored as it is
 * given. Joined, it gets a new token on top of the server's chain, unless it is what a
 * server has, whole: that keeps its token, or two devices that both choose it would
 * conflict again.
 */
export async function recordSettled(
  tx: ChangeTransaction,
  current: Note,
  updated: Note,
  prepared: PreparedChange,
  conflict: ConflictData | undefined,
  isServerSide: boolean
): Promise<void> {
  if (prepared.joined && !conflict) {
    await recordChange(tx, current, updated, prepared);
    return;
  }
  if (!prepared.joined) {
    clearSealedMarks(updated);
  } else if (conflict && !isServerSide) {
    Object.assign(updated, revise(current, prepared, await syncStateOf(tx, current.id), conflict), { onlyBinned: false });
  }
  await tx.objectStore(STORES.NOTES).put(updated);
}

/**
 * Keep a note in history as it is. Its number moves, which isn't a change to the note once
 * this device has joined: a version is then known by its own id.
 * @param build - Makes the version, or null if there is nothing to keep
 */
export async function recordVersion(
  noteId: string,
  build: (note: Note, existing: NoteVersion[], joined: boolean) => NoteVersion | null
): Promise<void> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const { ownToken } = await prepareAnyway('note', await getDB().get(STORES.NOTES, noteId), joined);

    const isDone = await writeTogether(NOTE_CHANGE_STORES, async tx => {
      if (await isJoinedIn(tx) !== joined) return false;
      const note = await tx.objectStore(STORES.NOTES).get(noteId);
      if (!note) return true;

      const versions = tx.objectStore(STORES.NOTE_VERSIONS);
      const version = build(note.contentHash ? note : forHistory(note, { ownToken }), await versions.index('noteId').getAll(noteId), joined);
      if (!version) return true;

      await versions.add(version);
      note.version = version.version;
      if (!joined) stampChange(note);
      await tx.objectStore(STORES.NOTES).put(note);
      return true;
    });
    if (isDone) return;
  }
}

// ---------------------------------------------------------------- New notes

export type PreparedNote = Pick<PreparedChange, 'joined' | 'contentHash' | 'token'>;

export async function prepareNew(note: Note, joined: boolean): Promise<PreparedNote> {
  return { joined, token: newToken(), contentHash: joined ? undefined : await cryptoService.computeContentHash(note) };
}

/** Store a new note */
export async function addNew(tx: Pick<IDBPTransaction<JotteryDB, typeof NEW_NOTE_STORES, 'readwrite'>, 'objectStore'>, note: Note, prepared: PreparedNote): Promise<Note> {
  if (!prepared.joined) {
    const contentHash = prepared.contentHash!;
    const made: Note = { ...note, contentHash, parentHash: null, hashChain: updateHashChain(contentHash, []) };
    await tx.objectStore(STORES.NOTES).add(made);
    return made;
  }

  // An import can bring back a note that was deleted here for good. It goes on from the deletion
  const deletions = tx.objectStore(STORES.DELETIONS);
  const deletion = await deletions.get(note.id);
  const isOver = !!deletion && deletion.kind !== 'search';
  const acceptedToken = isOver ? (deletion.synced ? deletion.token : deletion.acceptedToken) : undefined;
  const revision = extendChain(isOver ? {
    contentHash: deletion.token,
    hashChain: deletion.chain,
    acceptedToken,
  } : {}, prepared.token);
  const made: Note = { ...note, ...revision, needsSync: true, ...(acceptedToken && { serverHash: acceptedToken }) };
  if (isOver) await deletions.delete(note.id);
  await tx.objectStore(STORES.NOTES).add(made);
  return made;
}

/** Store a new note, made ready but for its hash or token */
export async function recordNew(note: Note): Promise<Note> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const prepared = await prepareNew(note, joined);
    const made = await writeTogether(NEW_NOTE_STORES, async tx =>
      await isJoinedIn(tx) === joined ? addNew(tx, note, prepared) : null);
    if (made) return made;
  }
}

/**
 * Not joined: store a new note over the one with its id, which goes into its history.
 * @returns Null if that one was changed since it was read, or if this device has joined,
 *   when its chain has to go on
 */
export async function recordNewOver(read: Note, note: Note): Promise<Note | null> {
  const made: Note = { ...note, version: read.version };
  const replacing = await prepareReplacing(read, made);
  const prepared = await prepareNew(made, false);
  return writeTogether([...NOTE_CHANGE_STORES, STORES.DELETIONS], async tx => {
    const current = await readAgain(tx, read, prepared);
    if (!current || !(await keepReplaced(tx, current, made, replacing, false))) return null;
    await tx.objectStore(STORES.NOTES).delete(note.id);
    return keepImported(tx, await addNew(tx, made, prepared), replacing, false);
  });
}

// ---------------------------------------------------------------- Deleting for good

/** The record of a deletion, by which other devices learn of it. Once joined it is a state of its own, on top of the item's */
function deletionOf(
  kind: 'note' | 'search',
  item: Note | SavedSearch,
  prepared: PreparedChange,
  syncState?: NoteSyncMetadata,
  deletedAt = new Date().toISOString()
): DeletionRecord {
  const { contentHash, hashChain, serverHash } = revise(item, prepared, syncState);
  return {
    id: item.id, deletedAt, synced: false, kind, token: contentHash, chain: hashChain, acceptedToken: serverHash,
  };
}

/**
 * When a note that is purged was last touched as far as this device knows: as it was put in the bin,
 * if nothing was changed in it there. The purge runs before the first sync after an unlock, so with the
 * date of now it would win over another device that has taken the note out of the bin since, and
 * delete it everywhere. The server of version 1 refuses this one, and the next pull brings the note.
 * It is a millisecond later, as another client can have written a finer time, which is cut here: dated
 * before the note's own last change, it would be refused too.
 */
function lastTouched({ deletedAt, modifiedAt }: Note): string {
  const known = [deletedAt, modifiedAt].map(date => Date.parse(asTimestampString(date ?? ''))).filter(time => !Number.isNaN(time));
  return new Date(known.length ? Math.min(Math.max(...known) + 1, Date.now()) : Date.now()).toISOString();
}

/**
 * Delete a note for good, with its history and what is known about its sync, and record it
 * @param isPurge - Nobody asked for it: the note was in the bin for long enough. It isn't done while
 * this device joins an account: another can have taken the note out of the bin, which moved no hash
 * in version 1, and this device only knows that at the end of the joining
 * @returns Whether it was done
 */
export async function recordNoteDeletion(id: string, { isPurge = false } = {}): Promise<boolean> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const prepared = await prepareAnyway('note', await getDB().get(STORES.NOTES, id), joined);

    const isDone = await writeTogether([...NOTE_CHANGE_STORES, STORES.DELETIONS], async tx => {
      if (await isJoinedIn(tx) !== joined) return false;
      const note = await tx.objectStore(STORES.NOTES).get(id);
      if (isPurge && (!note?.deleted || (await deviceIn(tx))?.joinStage !== undefined)) return 'left';
      const deletedAt = isPurge && note ? lastTouched(note) : new Date().toISOString();
      if (!joined) {
        await tx.objectStore(STORES.DELETIONS).put({ id, deletedAt, synced: false });
      } else if (note) {
        const current = { ...prepared, ownToken: note.contentHash || prepared.ownToken };
        await tx.objectStore(STORES.DELETIONS).put(deletionOf('note', note, current, await syncStateOf(tx, id), deletedAt));
      }

      await deleteVersionsIn(tx, id);
      await tx.objectStore(STORES.NOTES).delete(id);
      await tx.objectStore(STORES.SYNC_METADATA).delete(`note:${id}`);
      return true;
    });
    if (isDone) return isDone === true;
  }
}

// ---------------------------------------------------------------- Saved searches

/** Store a new saved search, encrypted */
export async function recordNewSearch(search: SavedSearch): Promise<SavedSearch> {
  return writeTogether([STORES.SAVED_SEARCHES, STORES.SEALED_SYNC], async tx => {
    const made = await isJoinedIn(tx) ? { ...search, ...extendChain({}, newToken()) } : search;
    await tx.objectStore(STORES.SAVED_SEARCHES).put(made);
    return made;
  });
}

/**
 * Change a saved search.
 * @param updates - What changes, encrypted
 * @returns It as stored then, or null if there is none
 */
export async function recordSearchChange(id: string, updates: Partial<SavedSearch>): Promise<SavedSearch | null> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const read = await getDB().get(STORES.SAVED_SEARCHES, id);
    if (!read) return null;
    if (joined && (await changedFields(SEARCH_FIELDS, read, { ...read, ...updates })).length === 0) return read;
    const prepared = await prepareAnyway('search', read, joined);

    const stored = await writeTogether([STORES.SAVED_SEARCHES, STORES.SEALED_SYNC], async tx => {
      const current = await tx.objectStore(STORES.SAVED_SEARCHES).get(id);
      if (await isJoinedIn(tx) !== joined || !isSameValue(current, read)) return null;

      const updated: SavedSearch = {
        ...read,
        ...updates,
        modifiedAt: new Date().toISOString(),
        version: read.version + 1,
        needsSync: true,
        ...(read.lackedToken && { lackedToken: undefined }),
        ...(joined && revise(read, prepared)),
      };
      await tx.objectStore(STORES.SAVED_SEARCHES).put(updated);
      return updated;
    });
    if (stored) return stored;
  }
}

/** Delete a saved search for good. Only a joined device records that */
export async function recordSearchDeletion(id: string): Promise<void> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const read = await getDB().get(STORES.SAVED_SEARCHES, id);
    const prepared = await prepareAnyway('search', read, joined);

    const isDone = await writeTogether([STORES.SAVED_SEARCHES, STORES.SEALED_SYNC, STORES.DELETIONS], async tx => {
      const current = await tx.objectStore(STORES.SAVED_SEARCHES).get(id);
      if (await isJoinedIn(tx) !== joined || !isSameValue(current, read)) return false;
      if (joined && current) await tx.objectStore(STORES.DELETIONS).put(deletionOf('search', current, prepared));
      await tx.objectStore(STORES.SAVED_SEARCHES).delete(id);
      return true;
    });
    if (isDone) return;
  }
}
