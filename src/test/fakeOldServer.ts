/**
 * A server of version 1 of the sync protocol, in memory: what docs/sync-protocol.md says of a push
 * and a pull by cursor, for an account that is then moved to version 2. It is honest, and its
 * clock is the devices'.
 */
import { convertDeletion, convertNote, convertSearch, convertVersion, type Converted } from '../lib/services/sealedConvert';
import { cryptoService, decryptJSON } from '../lib/services/crypto';
import { requireMasterKey } from '../lib/services/keyManager';
import type { Body } from '../lib/services/sealedBody';
import type { SyncKeys } from '../lib/services/sealedFormat';
import { deletionFrom, sealBody, sealDeletion, sealFile } from '../lib/services/sealedItems';
import type { AttachmentRef, SyncDeletion, SyncNote, SyncNoteVersion, SyncPushRequest, SyncRejected, SyncSavedSearch } from '../lib/types';
import { base64ToArrayBuffer } from '../lib/utils/base64';
import type { FakeRequest, FakeSealedServer, OldContents } from './fakeSealedServer';
import type { TestAccount } from './sealedAcceptance';
import { wire } from './sealedVault';

type Held<Of> = Of & { seq: number };
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
/** To the nanosecond, as the server does. Date.parse stops at the millisecond */
const isLater = (one: string, other: string) => {
  const rest = (date: string) => /\.(\d+)/.exec(date)?.[1].padEnd(9, '0') ?? '0'.repeat(9);
  return Date.parse(one) > Date.parse(other) || (Date.parse(one) === Date.parse(other) && rest(one) > rest(other));
};
const without = <Of extends { seq: number }>({ seq: _seq, ...rest }: Of) => rest;

export class FakeOldServer {
  readonly notes = new Map<string, Held<SyncNote>>();
  readonly tombstones = new Map<string, Held<SyncDeletion>>();
  readonly versions = new Map<string, Held<SyncNoteVersion>>();
  readonly searches = new Map<string, Held<SyncSavedSearch>>();
  readonly blobs = new Map<string, string>();
  /** The account's key, if a device has stored one */
  wrappedKey: { blob: string; kdfVersion: number; kdfIterations: number; updatedAt: string } | null = null;
  /** The account has been moved: nothing of version 1 is answered any more */
  isSealed = false;
  private seq = 0;
  private keysWritten = 0;

  /** What a move has to bring along */
  contents(): OldContents {
    const ids = (kind: string, held: Map<string, unknown>) => [...held.keys()].map(id => ({ kind, id }));
    return {
      items: [
        ...ids('note', this.notes), ...ids('note', this.tombstones), ...ids('search', this.searches),
        ...[...this.versions.values()].map(({ versionKey, noteId }) => ({ kind: 'version', id: versionKey, noteId })),
      ],
      blobs: [...this.blobs.keys()], seq: this.seq, keyUpdatedAt: this.wrappedKey?.updatedAt ?? null, bytes: JSON.stringify([this.notes, this.blobs].map(held => [...held.values()])).length,
    };
  }

  close(): void {
    this.isSealed = true;
  }

  /** Another device's change, whatever the server would say to it */
  touch(held: { seq: number }): void {
    held.seq = ++this.seq;
  }

  answer({ method, path, body }: FakeRequest): Response | undefined {
    if (path === '/api/v1/sync/status') return undefined;
    if (!path.startsWith('/api/v1/sync/') && path !== '/api/v1/auth/wrapped-key') return undefined;
    if (this.isSealed) return json({ error: 'refused', code: 'update_required' }, 426);
    if (path === '/api/v1/auth/wrapped-key') {
      if (method === 'PUT') this.putKey(body as { blob: string; kdfVersion: number; kdfIterations: number });
      return this.wrappedKey ? json(this.wrappedKey) : json({ error: 'none' }, 404);
    }
    if (path === '/api/v1/sync/push') return json(this.push(body as SyncPushRequest));
    if (path === '/api/v1/sync/pull') return json(this.pull(body as { cursor: string; limit: number; knownAttachmentIds: string[] }));
    const [, id] = /^\/api\/v1\/sync\/attachments\/(.+)$/.exec(path) ?? [];
    if (method === 'GET' && id) return this.blobs.has(id) ? json({ id, data: this.blobs.get(id) }) : json({ error: 'none' }, 404);
    return undefined;
  }

  putKey({ blob, kdfVersion, kdfIterations }: { blob: string; kdfVersion: number; kdfIterations: number }): void {
    this.wrappedKey = { blob, kdfVersion, kdfIterations, updatedAt: `old key ${++this.keysWritten}` };
  }

  private push({ notes, attachments, versions, savedSearches = [], deletions = [], attachmentsAuthoritative }: SyncPushRequest) {
    const accepted: { id: string; serverVersion: number; syncedAt: string }[] = [];
    const rejected: SyncRejected[] = [];
    const skippedDeleted: string[] = [];
    const rejectedDeletions: string[] = [];
    const syncedAt = new Date().toISOString();
    for (const { data, id } of attachments) this.blobs.set(id, data);
    for (const note of notes) {
      const tombstone = this.tombstones.get(note.id);
      const held = this.notes.get(note.id);
      if (tombstone && !isLater(note.modifiedAt, tombstone.deletedAt)) {
        skippedDeleted.push(note.id);
      } else if (held && !isBuiltOn(note, held)) {
        rejected.push(rejection(held));
      } else {
        this.tombstones.delete(note.id);
        const kept: AttachmentRef[] = attachmentsAuthoritative ? [] : (held?.attachments ?? []).filter(({ id }) => !note.attachments.some(each => each.id === id));
        this.notes.set(note.id, { ...note, attachments: [...note.attachments, ...kept], seq: ++this.seq });
        accepted.push({ id: note.id, serverVersion: note.version, syncedAt });
      }
    }
    for (const version of versions) {
      if (!accepted.some(({ id }) => id === version.noteId)) continue;
      const held = this.versions.get(version.versionKey);
      if (!held) this.versions.set(version.versionKey, { ...version, seq: ++this.seq });
      else if (held.contentHash === version.contentHash) Object.assign(held, { syncedAt: version.syncedAt, seq: ++this.seq });
    }
    for (const search of savedSearches) {
      const held = this.searches.get(search.id);
      if (!held || isLater(search.modifiedAt, held.modifiedAt)) this.searches.set(search.id, { ...search, seq: ++this.seq });
    }
    for (const { id, deletedAt } of deletions) {
      const held = this.notes.get(id);
      if (!held) continue;
      if (isLater(held.modifiedAt, deletedAt)) {
        rejectedDeletions.push(id);
        held.seq = ++this.seq;
      } else {
        this.notes.delete(id);
        for (const [key, { noteId }] of this.versions) if (noteId === id) this.versions.delete(key);
        this.tombstones.set(id, { id, deletedAt, seq: ++this.seq });
      }
    }
    const lacking = accepted.map(({ id }) => ({ noteId: id, attachmentIds: this.notes.get(id)?.attachments.map(each => each.id).filter(each => !this.blobs.has(each)) ?? [] }));
    return { accepted, rejected, errors: [], rejectedDeletions, skippedDeleted, attachmentWarnings: lacking.filter(({ attachmentIds }) => attachmentIds.length > 0) };
  }

  private pull({ cursor, limit, knownAttachmentIds }: { cursor: string; limit: number; knownAttachmentIds: string[] }) {
    const all = [this.notes, this.tombstones, this.versions, this.searches].flatMap(held => [...held.values()].map(({ seq }) => seq));
    const waiting = all.filter(seq => seq > Number(cursor)).sort((a, b) => a - b);
    const last = waiting[Math.min(limit, waiting.length) - 1] ?? Number(cursor);
    const page = <Of extends { seq: number }>(held: Map<string, Of>) =>
      [...held.values()].filter(({ seq }) => seq > Number(cursor) && seq <= last).sort((a, b) => a.seq - b.seq).map(without);
    const notes = page(this.notes);
    const wanted = new Set(notes.flatMap(({ attachments }) => attachments.map(({ id }) => id)).filter(id => this.blobs.has(id) && !knownAttachmentIds.includes(id)));
    return {
      notes, deletions: page(this.tombstones), versions: page(this.versions), savedSearches: page(this.searches),
      attachments: [...wanted].map(id => ({ id, data: this.blobs.get(id) })),
      syncedAt: new Date().toISOString(), totalCount: notes.length, hasMore: waiting.length > limit, nextCursor: String(last),
    };
  }

  /** Move the account: its items are sealed, with the master key that all its devices have, and version 1 is over */
  async moveInto(server: FakeSealedServer, account: TestAccount, keys: SyncKeys): Promise<void> {
    const plant = async <Of extends Body>(converted: Promise<Converted<Of>>, id: string) => {
      const result = await converted;
      if (!result.ok) throw new Error(`can't convert: ${result.cannotConvert}`);
      const { body } = result;
      server.plant(account, wire(body.type === 'deletion' ? await sealDeletion(deletionFrom({ kind: 'note', id }, body), keys) : await sealBody(body, keys)));
    };
    const attachments = (all: AttachmentRef[] | undefined) => Promise.all((all ?? []).map(async ({ id, filename, mimeType, size }) => ({ id, filename: filename.startsWith('{') ? await open(filename) : filename, mimeType, size })));
    for (const note of this.notes.values()) {
      await plant(convertNote({ ...note, content: await open(note.content), tags: await openTags(note.tags), attachments: await attachments(note.attachments) }, keys), note.id);
    }
    for (const version of this.versions.values()) {
      if (!this.notes.has(version.noteId)) continue;
      await plant(convertVersion({ ...version, content: await open(version.content), tags: await openTags(version.tags), attachments: await attachments(version.attachments) }, keys), version.versionKey);
    }
    for (const search of this.searches.values()) await plant(convertSearch({ ...search, name: await open(search.name), query: await open(search.query) }, keys), search.id);
    for (const tombstone of this.tombstones.values()) await plant(convertDeletion(tombstone, keys), tombstone.id);
    const { blobs } = server.vaultOf(account);
    for (const [id, data] of this.blobs) blobs.set(id, await sealFile(id, base64ToArrayBuffer(data), keys));
    this.isSealed = true;
  }
}

/** To the last byte: `decryptText` leaves out a byte order mark at the start */
const open = async (text: string) => new TextDecoder('utf-8', { ignoreBOM: true }).decode(await cryptoService.decryptBinary(JSON.parse(text), requireMasterKey()));
const openTags = async (tags: string[]) => (await Promise.all(tags.map(tag => decryptJSON<string | string[]>(JSON.parse(tag), requireMasterKey())))).flat();

function isBuiltOn(note: SyncNote, held: SyncNote): boolean {
  if (note.contentHash && note.parentHash && held.contentHash) {
    return [note.parentHash, note.contentHash, ...(note.hashChain ?? [])].includes(held.contentHash);
  }
  return !isLater(held.modifiedAt, note.modifiedAt);
}

const rejection = (held: SyncNote): SyncRejected => ({
  id: held.id, reason: 'conflict', ...Object.fromEntries(Object.entries(held).filter(([name]) => name !== 'id' && name !== 'seq')
    .map(([name, value]) => [`server${name[0].toUpperCase()}${name.slice(1)}`, value])),
} as SyncRejected);
