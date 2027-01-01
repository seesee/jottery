/** Accounts to move: one of version 1 with everything in it that years of use can leave, and a sealed one */
import { get } from 'svelte/store';
import { vi } from 'vitest';
import { CRYPTO_WRAPPING_ITERATIONS } from '../lib/constants';
import { cryptoService } from '../lib/services/crypto';
import { getDB, STORES } from '../lib/services/db';
import { requireMasterKey } from '../lib/services/keyManager';
import type { Body } from '../lib/services/sealedBody';
import { deriveSyncKeys, openBlob, sealBlob, unwrapSyncKey, type SyncKeys } from '../lib/services/sealedFormat';
import { openSealed } from '../lib/services/sealedItems';
import type { LeftItem, MoveOutcome } from '../lib/services/sealedMove';
import { syncRepository } from '../lib/services/syncRepository';
import { vaultReloads } from '../lib/stores/storeHelpers';
import type { AttachmentRef, SyncNote, SyncNoteVersion, SyncSavedSearch } from '../lib/types';
import { arrayBufferToBase64, base64ToUint8Array } from '../lib/utils/base64';
import { FakeOldServer } from './fakeOldServer';
import { FakeSealedServer } from './fakeSealedServer';
import { hash, oldVault, USER, wrappedFor } from './oldVault';
import type { TestAccount } from './sealedAcceptance';
import { EARLIER, encrypt, ID, joinAccount, NOW, noteBody, searchBody, sealed, sealedDeletion, token, versionBody, type JoinedVault } from './sealedVault';
import { LOCAL_KEY, PASSWORD } from './secrets';

/** Derive keys from passwords as quickly as from anything else. They still tell one password, salt and count from another */
const derive = crypto.subtle.deriveKey.bind(crypto.subtle);
export function quickPasswords(): void {
  vi.spyOn(crypto.subtle, 'deriveKey').mockImplementation(((algorithm: { name: string; iterations?: number }, ...rest: unknown[]) =>
    (derive as (...args: unknown[]) => Promise<CryptoKey>)(algorithm.name === 'PBKDF2' ? { ...algorithm, iterations: 1 + algorithm.iterations! % 97 } : algorithm, ...rest)) as never);
}

export interface OldWorld extends JoinedVault { old: FakeOldServer }

/** The key of an account of version 1, as a device stores it on the server */
export async function wrappedOld(password: string, key: Uint8Array = LOCAL_KEY) {
  const wrappingKey = await cryptoService.deriveWrappingKey(password, USER, CRYPTO_WRAPPING_ITERATIONS);
  return { blob: JSON.stringify(await cryptoService.wrapMasterKey(wrappingKey, key)), kdfVersion: 1, kdfIterations: CRYPTO_WRAPPING_ITERATIONS };
}

/** This device syncs an account of version 1 that has nothing yet */
export async function oldWorld(): Promise<OldWorld> {
  const vault = await oldVault();
  const old = new FakeOldServer();
  vault.server.old = old;
  Object.assign(vault.server.vaultOf(vault.account), { state: 'legacy', generation: 0, highest: 0 });
  old.putKey(await wrappedOld(PASSWORD));
  return { ...vault, old };
}

export const bytesOf = (text: string) => new TextEncoder().encode(text);
const oldTags = async (...lists: unknown[]) => Promise.all(lists.map(tags => encrypt(JSON.stringify(tags))));
const oldFile = async (n: number, filename?: string): Promise<AttachmentRef> =>
  ({ id: ID(n), filename: filename ?? await encrypt(`file ${n}.txt`), mimeType: 'text/plain', size: 6, data: ID(n) });
const plainFile = (n: number) => bytesOf(`file ${n}`);
export const oldBlob = async (bytes: Uint8Array) =>
  arrayBufferToBase64(bytesOf(JSON.stringify(await cryptoService.encryptBinary(bytes.slice().buffer as ArrayBuffer, requireMasterKey()))));

export async function oldNote(n: number | string, over: Partial<SyncNote> & { text?: string } = {}): Promise<SyncNote> {
  const { text = `text ${n}`, ...rest } = over;
  const contentHash = hash(`note ${n}`);
  return {
    id: typeof n === 'string' ? n : ID(n), createdAt: EARLIER, modifiedAt: EARLIER, content: await encrypt(text), tags: [], attachments: [], pinned: false,
    archived: false, deleted: false, version: 1, contentHash, parentHash: null, hashChain: [contentHash], ...rest,
  };
}
export async function oldVersion(note: number | string, version: number, over: Partial<SyncNoteVersion> & { text?: string } = {}): Promise<SyncNoteVersion> {
  const { text = `text ${note} at ${version}`, ...rest } = over;
  const noteId = typeof note === 'string' ? note : ID(note);
  return {
    versionKey: `${noteId}:${version}`, noteId, version, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt(text), tags: [], attachments: [], reason: 'sync',
    contentHash: hash(`note ${note} at ${version}`), ...rest,
  };
}
export const oldSearch = async (n: number, over: Partial<SyncSavedSearch> = {}): Promise<SyncSavedSearch> =>
  ({ id: ID(n), name: await encrypt(`search ${n}`), query: await encrypt('#work'), order: n, createdAt: EARLIER, modifiedAt: EARLIER, deleted: false, version: 1, ...over });

export interface OldThings { notes?: SyncNote[]; versions?: SyncNoteVersion[]; searches?: SyncSavedSearch[]; gone?: number[]; files?: number[] }
/** Put them there as the server of then had taken them */
export async function plantOld({ old }: Pick<OldWorld, 'old'>, { notes = [], versions = [], searches = [], gone = [], files = [] }: OldThings): Promise<void> {
  const held = <Of extends object>(one: Of): Of & { seq: number } => {
    const row = { ...one, seq: 0 };
    old.touch(row);
    return row;
  };
  for (const note of notes) old.notes.set(note.id, held(note));
  for (const version of versions) old.versions.set(version.versionKey, held(version));
  for (const search of searches) old.searches.set(search.id, held(search));
  for (const n of gone) old.tombstones.set(ID(n), held({ id: ID(n), deletedAt: NOW }));
  for (const n of files) old.blobs.set(ID(n), await oldBlob(plainFile(n)));
}

/** Everything that can be converted: all that an account has after years */
export async function plantMuch(world: OldWorld): Promise<void> {
  await plantOld(world, {
    files: [40, 41, 42, 44],
    notes: [
      await oldNote(1, { text: '\uFEFF# Title\nbody', tags: await oldTags(['Work', 'home']), attachments: [await oldFile(40)], pinned: true, color: 'red', syntaxLanguage: 'rust', wordWrap: false }),
      await oldNote(2, { tags: await oldTags('one by', 'one'), contentHash: undefined, parentHash: undefined, hashChain: undefined }),
      await oldNote(3, { deleted: true, deletedAt: NOW, modifiedAt: NOW }),
      await oldNote(4, { archived: true, archivedAt: EARLIER, locked: true, lockedAt: EARLIER, attachments: [await oldFile(41, 'as it was.txt'), await oldFile(43)] }),
    ],
    versions: [
      await oldVersion(1, 1, { attachments: [await oldFile(42)] }), await oldVersion(1, 2), await oldVersion(4, 1, { contentHash: undefined }),
      await oldVersion(4, 2, { versionKey: ID(51) }),
    ],
    searches: [await oldSearch(20), await oldSearch(21, { deleted: true, deletedAt: NOW })],
    gone: [5],
  });
}

/** What can't be converted, one of each kind */
export async function plantBad(world: OldWorld): Promise<void> {
  await plantOld(world, {
    notes: [
      await oldNote(60, { content: JSON.stringify({ ciphertext: btoa('nothing that opens, whatever'), iv: btoa('twelve bytes') }) }),
      await oldNote('my-note', { text: '# Kept\n![f](attachment:my-file) ![g](attachment:' + ID(40) + ')', attachments: [{ ...await oldFile(40), id: 'my-file', data: 'my-file' }, await oldFile(40)] }),
      await oldNote(61, { createdAt: 'then', modifiedAt: 'some day', text: 'undated' }),
    ],
    versions: [await oldVersion('my-note', 1), await oldVersion(60, 1)],
  });
  world.old.blobs.set('my-file', await oldBlob(bytesOf('mine')));
  world.old.blobs.set(ID(62), btoa('nothing'));
}

/** What the server has for everybody, opened with the key that the password gives */
export interface Opened {
  keys: SyncKeys;
  /** By `kind id`, each with all that the server was told of it */
  items: Map<string, { body: Body; rev: string; ancestors: string[]; blobs: string[]; noteId: string | null }>;
  files: Map<string, string>;
}
export async function openAccount(server: FakeSealedServer, account: TestAccount, password = PASSWORD): Promise<Opened> {
  const { wrappedKey, generation, keyId, items, blobs } = server.vaultOf(account);
  const keys = await deriveSyncKeys(await unwrapSyncKey(wrappedKey, password, USER, generation));
  if (keys.keyId !== keyId) throw new Error('the account has another key than it says');
  const opened: Opened = { keys, items: new Map(), files: new Map() };
  for (const { item: { kind, id, rev, ancestors, blobs: named, noteId, gone, data } } of items.values()) {
    const result = await openSealed({ kind: kind as 'note', id, rev, ancestors, blobs: named, noteId, gone, data: base64ToUint8Array(data) }, keys);
    if (!result.ok) throw new Error(`${kind} ${id} doesn't open`);
    opened.items.set(`${kind} ${id}`, { body: result.body, rev, ancestors, blobs: named, noteId });
  }
  for (const [id, bytes] of [...blobs].sort(([a], [b]) => a < b ? -1 : 1)) opened.files.set(id, new TextDecoder().decode(await openBlob(keys, id, bytes)));
  return opened;
}

/** What an account of version 1 is to become under these keys, worked out without the move */
export async function expectedOf(old: FakeOldServer, keys: SyncKeys): Promise<Opened> {
  const server = new FakeSealedServer();
  const account = server.account();
  const { isSealed } = old;
  await old.moveInto(server, account, keys);
  old.isSealed = isSealed;
  const opened: Opened = { keys, items: new Map(), files: new Map() };
  for (const { item: { kind, id, rev, ancestors, blobs, noteId, gone, data } } of server.vaultOf(account).items.values()) {
    const result = await openSealed({ kind: kind as 'note', id, rev, ancestors, blobs, noteId, gone, data: base64ToUint8Array(data) }, keys);
    if (!result.ok) throw new Error(`${kind} ${id} doesn't open`);
    opened.items.set(`${kind} ${id}`, { body: result.body, rev, ancestors, blobs, noteId });
  }
  for (const [id, bytes] of [...server.vaultOf(account).blobs].sort(([a], [b]) => a < b ? -1 : 1)) opened.files.set(id, new TextDecoder().decode(await openBlob(keys, id, bytes)));
  return opened;
}

/** A device that has joined a sealed account with a little of everything */
export async function sealedWorld(): Promise<JoinedVault> {
  const vault = await oldVault();
  const { server, account, keys } = vault;
  await joinAccount(account);
  await syncRepository.updateMetadata({ lastSyncAt: EARLIER });
  Object.assign(server.vaultOf(account), { wrappedKey: await wrappedFor(PASSWORD), keyUpdatedAt: 'first' });
  const file = (n: number) => ({ id: ID(n), filename: `file ${n}`, mimeType: 'text/plain', size: 6, extra: {} });
  const note = await sealed(keys, noteBody({ content: 'first', attachments: [file(40), file(43)], hashChain: [token('now'), token('before')], extra: { later: [1, { field: true }] } }));
  for (const item of [
    note, await sealed(keys, noteBody({ id: ID(2), content: 'binned', deleted: true, deletedAt: NOW })),
    await sealed(keys, versionBody({ attachments: [file(42)] })), await sealed(keys, versionBody({ versionKey: `${ID(1)}:4`, content: 'older' })),
    await sealed(keys, searchBody()), await sealedDeletion(keys, ID(5), [token('gone'), token('was there')]), await sealedDeletion(keys, ID(22), [token('gone')], 'search'),
  ]) server.plant(account, item);
  for (const n of [40, 42, 44]) server.vaultOf(account).blobs.set(ID(n), await sealBlob(keys, ID(n), plainFile(n)));
  return vault;
}

/** How many rows the move has here */
export const rowsLeft = () => getDB().count(STORES.SEALED_MOVE);

export type Shown = Pick<LeftItem, 'name' | 'entry'>;
/** What a move asks about, as the interface hands it back */
export const shownBy = (outcome: MoveOutcome): Shown[] => outcome.state === 'needsAgreement' ? outcome.items.map(({ name, entry }) => ({ name, entry })) : [];

/** Agree to whatever is asked about, for as long as there is something new */
export async function agreeing(go: (agreed: Shown[]) => Promise<MoveOutcome>): Promise<{ outcome: MoveOutcome; agreed: Shown[] }> {
  let agreed: Shown[] = [];
  const copied = new Set<string>();
  for (let times = 0; times < 5; times++) {
    const outcome = await go(agreed);
    outcome.copiedNoteIds?.forEach(id => copied.add(id));
    if (outcome.state !== 'needsAgreement') return { outcome: { ...outcome, ...(copied.size > 0 && { copiedNoteIds: [...copied] }) }, agreed };
    agreed = [...agreed, ...shownBy(outcome)];
  }
  throw new Error('it asks for ever');
}

/**
 * Another device's note comes up once the joining has read all that it will, so that only a sync
 * after it brings it. The list is read anew then, and the account looked at after that
 */
export function arrivesAfterJoining({ server, account }: Pick<JoinedVault, 'server' | 'account'>): void {
  const reloads = get(vaultReloads);
  server.before = async ({ path }) => {
    if (path !== '/api/v2/vault' || get(vaultReloads) === reloads) return undefined;
    server.before = undefined;
    server.plant(account, await sealed((await openAccount(server, account)).keys, noteBody({ id: ID(700), content: 'from another device' })));
    return undefined;
  };
}
