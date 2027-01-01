/**
 * Several devices of one sealed account, each a whole client with a vault of its own, that do at
 * random what people do with their notes. Only one can be in use at a time, as there is one of
 * each service: `use` puts another one's database and key in their place.
 */
import { IDBFactory } from 'fake-indexeddb';
import { get } from 'svelte/store';
import { addMessages, locale } from 'svelte-i18n';
import { vi } from 'vitest';
import { attachmentService } from '../lib/services/attachmentService';
import { createBatchedBackup, restoreFromBackup } from '../lib/services/backupService';
import { addTagsToNotes, archiveNotes, combineNotes, deleteNotes, removeTagsFromNotes, setColorForNotes } from '../lib/services/bulkOperationsService';
import { getConflictInfo, resolveKeepBoth, resolveKeepBothDrawings, resolveKeepMine, resolveKeepServer } from '../lib/services/conflictService';
import { cryptoService } from '../lib/services/crypto';
import { closeDB, getDB, initDB, STORES } from '../lib/services/db';
import { encryptionRepository } from '../lib/services/encryptionRepository';
import { importNotes, type ImportStrategy } from '../lib/services/exportService';
import { changePassword, unwrapServerBlob } from '../lib/services/initService';
import { keyManager, requireMasterKey } from '../lib/services/keyManager';
import { noteService } from '../lib/services/noteService';
import * as savedSearches from '../lib/services/savedSearchRepository';
import { asRead, type Body, type NoteBody } from '../lib/services/sealedBody';
import { deriveSyncKeys, openBlob, unwrapSyncKey, type SyncKeys } from '../lib/services/sealedFormat';
import { bodyOfNote, bodyOfSearch, bodyOfVersion, openSealed } from '../lib/services/sealedItems';
import { join, joinWith } from '../lib/services/sealedJoin';
import { giveUpMove, runMove, type MoveOutcome } from '../lib/services/sealedMove';
import { emptyOutcome, type SealedOutcome } from '../lib/services/sealedRun';
import { syncSealed } from '../lib/services/sealedSync';
import { checkServerPassword } from '../lib/services/sealedVault';
import { isInConflict, isUnsent, sentKey, syncRepository } from '../lib/services/syncRepository';
import { syncService } from '../lib/services/syncService';
import { isLocked, notes, settings } from '../lib/stores/appStore';
import type { Attachment, ExportData, Note, NoteSyncMetadata, NoteVersion, SavedSearch, SealedItem } from '../lib/types';
import { base64ToArrayBuffer } from '../lib/utils/base64';
import { DRAWING_LANGUAGE, withPageAppended, withPageRemoved } from '../lib/utils/drawingNote';
import { createSaveQueue, EditorSession, stateOf, type EditorState, type SaveQueue } from '../lib/utils/editorSession';
import { registerPendingSave } from '../lib/utils/pendingSave';
import { FakeOldServer } from './fakeOldServer';
import { FakeSealedServer } from './fakeSealedServer';
import { quickPasswords, wrappedOld } from './movingVault';
import { envelopeFor, wrappedFor } from './oldVault';
import { closeAt, points, reset } from './points';
import { OTHER_PASSWORD, PASSWORD } from './secrets';
import type { TestAccount } from './sealedAcceptance';
import { DAY, ID, NOW, SYNC_KEY } from './sealedVault';
import { joinAtOnce } from './joinAtOnce';

/** Numbers from 0 to 1, the same for the same seed */
function random(seed: number): () => number {
  let state = seed;
  return () => {
    state = state + 0x6D2B79F5 | 0;
    let mixed = Math.imul(state ^ state >>> 15, 1 | state);
    mixed = mixed + Math.imul(mixed ^ mixed >>> 7, 61 | mixed) ^ mixed;
    return ((mixed ^ mixed >>> 14) >>> 0) / 4294967296;
  };
}

/** A text that somebody typed, which has to be somewhere for ever, unless one of these is true */
interface Typed {
  mark: string;
  at: number;
  /** Where it was typed */
  by: string;
  /** It came from a file, whose date is that of its note */
  isImported?: boolean;
  /** Its save had finished, so that the app may be closed */
  isSaved: boolean;
  /** The app was closed before that */
  isUnsaved: boolean;
  /** The app was closed with it in the editor, so that no closing version was made of it */
  isCutOff: boolean;
  /** The same person typed over it, in the same sitting at the same device, with it in front of them */
  isTypedOver: boolean;
  /**
   * Somebody typed over it later who had it in front of them, when no history had it. A note gets
   * a version as its editor closes, so there is none of a sitting that ended
   * with the app, or of one that still goes on at another device.
   */
  overLater?: 'a sitting that the app ended' | 'another device\'s sitting' | 'a version that went with a lost device';
  /** The notes that had it in their history on some device. Nothing may take it out again but their deletion */
  inHistoryOf: Set<string>;
  /** Those, and the notes that said it */
  seenIn: Set<string>;
  /** Its note went from the device where it was typed, and was the note's text there, without anybody there deleting it */
  isTaken: boolean;
  /**
   * Its note went by a deletion made with version 1, later than any change of the note as it was: that beats
   * a change that whoever deleted the note never saw, in version 1 and as a device joins
   */
  isTakenBefore?: boolean;
  /**
   * It was typed after a deletion that still waits on a device that hasn't joined, and somebody put an import
   * over it meanwhile, with the older date of its file. That gives way to the deletion, and the history goes too
   */
  isUnderImport?: boolean;
  /** It was nowhere any more when the account was moved */
  isLostBefore?: boolean;
  /** Its note was deleted for good by somebody who had it in front of them */
  isDeleted: boolean;
  /** The notes that were deleted for good by somebody who had it in front of them there */
  deletedFrom: Set<string>;
  /** Its last note was, when the others that had it at that device had been at another, and only had to go here too */
  deletedAfter?: string[];
  /** It was only on a device that then got an old backup, or only there in a history */
  isLeft: boolean;
  isHistoryLeft: boolean;
}

/** No picture loads in these tests, so none gets a thumbnail */
class NoImage {
  onerror?: () => void;
  set src(_: string) { queueMicrotask(() => this.onerror?.()); }
}

const addText = (all: Map<string, string>, id: string, text: string) => all.set(id, `${all.get(id) ?? ''}\n${text}`);

interface Editor {
  session: EditorSession;
  queue: SaveQueue;
  held: EditorState;
  /** Typed since it was opened, and not typed over */
  fresh: Typed[];
  isSaving: boolean;
  stop: () => void;
}

export interface Device {
  name: string;
  factory: IDBFactory;
  keyBytes: Uint8Array;
  account: TestAccount;
  editor?: Editor;
  backup?: Awaited<ReturnType<typeof createBatchedBackup>>;
  /** What of `edited` is in that */
  editedInBackup?: Set<string>;
  /** Files that nothing names, as the app was closed or a sync stopped before they could go. The app has a tidy-up for them */
  strays: Set<string>;
  /** What each note said when it was last looked at, with the date of its last change but putting it in the bin, and the notes that were deleted for good here */
  texts: Map<string, { text: string; changedAt: number }>;
  deleted: Set<string>;
  /** Notes that somebody changed here, which no server is known to have taken yet. Putting one in the bin doesn't count */
  edited: Set<string>;
  /** The changes of each note that have been seen here */
  known: Map<string, Set<string>>;
  /** The chain of each note when it was last looked at */
  chains: Map<string, string[]>;
  /** What the history of each note has had here. As long as the note is here, all of it has to be there */
  histories: Map<string, Set<Typed>>;
  /** The files that were here when it was last looked at */
  files: Set<string>;
  /** When each note was deleted for good here, until this device has joined */
  waiting: Map<string, number>;
  /** It has begun to move the account, and so may hold something of version 2 before it has joined */
  isMover?: boolean;
  /** Of its vault, which needn't be the account's, and all that it has had */
  password: string;
  passwords: Set<string>;
  /** The key that the account had when it was last changed here, if this device was in it */
  changedFor?: string;
  passwordInBackup?: string;
}

export class Household {
  readonly server = new FakeSealedServer();
  /** What the account was synced with until it was moved */
  readonly old?: FakeOldServer;
  readonly devices: Device[] = [];
  readonly log: string[] = [];
  readonly typed: Typed[] = [];
  /** Files that something left behind */
  readonly leaks: string[] = [];
  /** Texts that went from a history whose note is still there, and a server's key that nobody gave it */
  readonly faults: string[] = [];
  /** Every password that somebody has had for anything, and which of them the account's key was last under */
  private readonly passwords = [PASSWORD];
  private accountPassword = PASSWORD;
  /** Notes that somebody deleted for good. One that others had changed meanwhile can be back */
  readonly deleted = new Set<string>();
  /** When each of them was last deleted at a device that hadn't joined yet */
  private readonly deletedBefore = new Map<string, number>();
  /** All that each of them had been, as far as the device knew that deleted it. As that it may not be back */
  private readonly deletedAs = new Map<string, Set<string>>();
  /** When each was last, and whether somebody had changed it unseen by who deleted it, or has since. Without that it may not be back at all */
  private readonly deletedAt = new Map<string, number>();
  private readonly isUnseen = new Map<string, boolean>();
  /** The other side of the conflict that each was in at that moment, on the device that deleted it. Nobody had decided about that one */
  private readonly undecided = new Map<string, { hash?: string; text: string }>();
  /** The changes of each note that people made, and those that each state of a note has in it, by its date. No two things happen at one time */
  private readonly changes = new Map<string, Set<string>>();
  private readonly changesIn = new Map<string, Set<string>>();
  /** Files that were only on a device that then got an old backup */
  readonly leftFiles = new Set<string>();
  /** How often each thing was done, over all runs of a test */
  static done = new Map<string, number>();
  private keys!: SyncKeys;
  private readonly roll: () => number;
  private readonly rollKey: () => number;
  private count = 0;
  private isSyncing = false;
  private clock = Date.parse(NOW);
  private current?: Device;

  static count(what: string, more = 1): void {
    Household.done.set(what, (Household.done.get(what) ?? 0) + more);
  }

  /** The devices move the account themselves, to a new key too. Otherwise it is moved all at once, or not at all */
  private readonly isMoving: boolean;

  /** @param isOld - All have synced with version 1 until now, and join as the account has been moved */
  constructor(seed: number, { isOld = false, isMoving = false } = {}) {
    this.isMoving = isMoving;
    if (isOld) this.server.old = this.old = new FakeOldServer();
    this.roll = random(seed);
    this.rollKey = random(~seed);
  }

  // -------------------------------------------------------------- Devices

  async open(count: number): Promise<void> {
    vi.useFakeTimers({ toFake: ['Date'], now: this.clock });
    vi.stubGlobal('fetch', this.server.fetch);
    vi.stubGlobal('Image', NoImage);
    // Stores are read in the order of their keys, so a seed has to make the same ones again
    const bytes = <T extends ArrayBufferView>(into: T): T => {
      const all = new Uint8Array(into.buffer, into.byteOffset, into.byteLength);
      for (let index = 0; index < all.length; index += 4) {
        const four = this.rollKey() * 4294967296;
        for (let n = 0; n < 4 && index + n < all.length; n++) all[index + n] = four >>> 8 * n;
      }
      return into;
    };
    vi.spyOn(crypto, 'getRandomValues').mockImplementation(bytes as typeof crypto.getRandomValues);
    vi.spyOn(crypto, 'randomUUID').mockImplementation(() => {
      const hex = [...bytes(new Uint8Array(16))].map(byte => byte.toString(16).padStart(2, '0')).join('');
      return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-8${hex.slice(17, 20)}-${hex.slice(20)}`;
    });
    addMessages('en-GB', {});
    await locale.set('en-GB');
    isLocked.set(false);
    settings.update(all => ({ ...all, syncEnabled: true }));
    this.keys = await deriveSyncKeys(SYNC_KEY);
    if (this.isMoving) quickPasswords();
    for (let n = 0; n < count; n++) {
      const account = this.server.account(this.devices[0]?.account);
      this.devices.push({ name: 'ABC'[n], factory: new IDBFactory(), keyBytes: new Uint8Array(32).fill(this.old ? 1 : n + 1), account, strays: new Set(), texts: new Map(), deleted: new Set(), edited: new Set(), known: new Map(), chains: new Map(), histories: new Map(), files: new Set(), waiting: new Map(), password: PASSWORD, passwords: new Set([PASSWORD]) });
      await this.use(this.devices[n]);
      await this.setUp();
    }
    if (!this.isMoving) return;
    this.old?.putKey(await wrappedOld(PASSWORD, this.devices[0].keyBytes));
    const vault = this.server.vaultOf(this.devices[0].account);
    vault.wrappedKey = await wrappedFor(PASSWORD);
    if (this.old) Object.assign(vault, { state: 'legacy', generation: 0, highest: 0 });
  }

  close(): void {
    reset();
    for (const { editor } of this.devices) editor?.stop();
    closeDB();
    keyManager.clearMasterKey();
    notes.set([]);
    syncService.cancelPendingBackgroundSync();
    isLocked.set(true);
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }

  async use(device: Device): Promise<void> {
    if (this.current === device) return;
    this.current?.editor?.stop();
    this.current = device;
    closeDB();
    globalThis.indexedDB = device.factory;
    const key = await crypto.subtle.importKey('raw', device.keyBytes as BufferSource, 'AES-GCM', true, ['encrypt', 'decrypt']);
    keyManager.setMasterKey({ key, keyBytes: device.keyBytes, derivedAt: Date.now() });
    await initDB();
    if (device.editor) this.listenTo(device.editor);
  }

  private get device(): Device { return this.current!; }

  /** A vault that is new, or was just restored, joins the account */
  private async setUp(): Promise<void> {
    const { account, keyBytes } = this.device;
    if (!await encryptionRepository.getMetadata()) {
      await encryptionRepository.setMetadata(this.isMoving ? await envelopeFor(this.device.password, keyBytes) : { createdAt: NOW, algorithm: 'AES-256-GCM', envelopeVersion: 1, deviceSalt: btoa('salt'), localWrappedMaster: btoa(String(keyBytes[0])) });
    }
    const apiKey = JSON.stringify(await cryptoService.encryptText(account.apiKey, requireMasterKey()));
    await syncRepository.updateMetadata({ syncEnabled: true, syncEndpoint: account.endpoint, userId: ID(900), clientId: ID(901), apiKey });
    if (!this.old) await joinAtOnce(SYNC_KEY, account.generation, account.keyId);
  }

  /** Somebody moves the account, from a device that is then the first in it */
  private async move(): Promise<void> {
    await this.leaveEditor();
    this.say('moves the account');
    await this.syncInPeace();
    await this.excuseTexts();
    await this.old!.moveInto(this.server, this.device.account, this.keys);
    await this.syncInPeace();
  }

  /**
   * Somebody moves the account, or gives it another key, and it isn't done at once: the connection
   * is lost, the app is closed, somebody works on meanwhile, gives it up or goes on at another
   * device. In between all go about their day.
   */
  private async moveThemselves(): Promise<void> {
    const purpose = this.old && !this.old.isSealed ? 'upgrade' : 'replaceKey';
    const { generation } = this.server.vaultOf(this.device.account);
    const isMoved = () => this.server.vaultOf(this.devices[0].account).generation > generation;
    Household.count(`a move: ${purpose}`);
    let mover = this.device;
    for (let tries = 1; !isMoved(); tries++) {
      if (tries > 30) throw new Error('the account can\'t be moved');
      await this.use(mover);
      await this.leaveEditor();
      await this.syncInPeace();
      if (this.old && !this.old.isSealed) await this.excuseTexts();
      const how = tries > 5 ? 'well' : this.pick(['well', 'well', 'closed', 'closed', 'closed', 'offline', 'meanwhile', 'meanwhile', 'given up', 'stopped']);
      await this.moveOnce(purpose, how);
      if (isMoved()) break;
      if (this.chance(0.25)) {
        mover = this.pick(this.devices);
        Household.count('a move from another device');
      }
      for (let acts = this.below(4); acts > 0; acts--) {
        await this.use(this.pick(this.devices));
        if (this.chance(0.5)) await this.syncSomehow();
        else if (this.chance(0.2)) await this.changeThePassword();
        else await this.act();
      }
    }
    await this.use(this.pick(this.devices));
  }

  // -------------------------------------------------------------- Passwords

  private newPassword(): string {
    this.passwords.push(`${OTHER_PASSWORD}-${this.passwords.length}`);
    return this.passwords.at(-1)!;
  }

  /** What opens the account's key */
  private async readPassword(): Promise<string> {
    const old = this.old && !this.old.isSealed ? this.old.wrappedKey! : undefined;
    const { wrappedKey, generation } = this.server.vaultOf(this.devices[0].account);
    for (const password of [...this.passwords].reverse()) {
      if (old ? await unwrapServerBlob(old, password, ID(900)) : await unwrapSyncKey(wrappedKey, password, ID(900), generation).catch(() => undefined)) return password;
    }
    throw new Error('the account\'s key is under a password that nobody has');
  }

  /**
   * The account's key stays under the password that somebody last named for it. A change of a vault's password
   * takes it along if that was the same one, or if the device is in the account by then, whatever it had.
   * @param named - What somebody has just named
   */
  private async lookAtPassword(named = this.accountPassword): Promise<void> {
    if (!this.isMoving || points.isClosed) return;
    const { password, passwords, changedFor } = this.device;
    this.device.changedFor = undefined;
    this.accountPassword = await this.readPassword();
    const isTakenAlong = passwords.has(named) || changedFor === this.server.vaultOf(this.device.account).keyId;
    if (this.accountPassword === named || (isTakenAlong && this.accountPassword === password)) return;
    this.say(`the account's password should be ${named}, and is ${this.accountPassword}`);
    this.faults.push(`the account is under ${this.accountPassword} instead of ${named}`);
  }

  /** As in the settings of this device */
  private async changeThePassword(): Promise<void> {
    const { device } = this;
    const before = device.password;
    device.password = this.newPassword();
    device.passwords.add(device.password);
    this.say(`changes its password to ${device.password}`);
    const isOld = !!this.old && !this.old.isSealed;
    Household.count(`a password changed${this.isSyncing ? ' in the middle of a move' : ''}, ${isOld ? 'version 1' : before === this.accountPassword ? 'the account\'s too' : 'this vault\'s alone'}`);
    const { keyId } = this.server.vaultOf(device.account);
    if ((await syncRepository.getSealedDevice())?.keyId === keyId) device.changedFor = keyId;
    await changePassword(before, device.password);
    // Version 1 has one password for all, which the last to change it says
    if (!this.isSyncing) await this.lookAtPassword(isOld ? device.password : undefined);
  }

  /** What every unlock does, of a device that is in the account */
  private async unlock(): Promise<void> {
    if (!this.isMoving || !await syncRepository.isJoined()) return;
    await checkServerPassword(this.device.password).catch((error: unknown) => {
      // Until it has the new key, it has no say in its password
      if (!(error instanceof Error && error.name === 'SyncStopped')) throw error;
    });
    await this.lookAtPassword();
  }

  /** All that was wrong on the way, and in the end every device knows whether its password opens the account's key */
  async allFaults(): Promise<string[]> {
    for (const device of this.isMoving ? this.devices : []) {
      await this.use(device);
      await this.unlock();
      const isToldSo = !!(await syncRepository.getSealedDevice())?.passwordChangedElsewhere;
      if (isToldSo !== (device.password !== this.accountPassword)) this.faults.push(`${device.name} is told ${isToldSo ? 'falsely' : 'nothing'} of another password`);
    }
    return this.faults;
  }

  /** A life doesn't go on while the server still answers, or somebody still does something in the middle of that */
  private async whenAnswered(): Promise<void> {
    if (await this.server.whenIdle() > 0) Household.count('an answer that nobody waited for');
  }

  private async moveOnce(purpose: 'upgrade' | 'replaceKey', how: string): Promise<void> {
    const { account } = this.device;
    const at = 1 + this.below(70);
    const person = new AbortController();
    this.pass(1000);
    let isLost = false;
    if (how === 'closed' || how === 'given up') {
      this.server.after = async () => { await points.pass?.('request'); return undefined; };
      closeAt(at);
    } else if (how === 'offline') {
      const lost = () => { if (isLost || (isLost = this.chance(0.04))) throw new TypeError('lost'); return Promise.resolve(undefined); };
      this.server.before = lost;
      this.server.after = lost;
    } else if (how === 'meanwhile' || how === 'stopped') {
      this.server.after = async () => { await points.pass?.('request'); return undefined; };
      let left = at;
      points.pass = async () => {
        if (--left > 0 || this.device.editor?.isSaving) return;
        points.pass = undefined;
        if (how === 'stopped') return person.abort();
        this.say('(meanwhile)');
        this.isSyncing = true;
        await (this.chance(0.4) ? this.changeThePassword() : this.act());
        this.isSyncing = false;
      };
    }
    this.device.isMover = true;
    const passwordBefore = this.device.password;
    const password = this.accountPassword;
    const kind = purpose === 'replaceKey' ? this.pick(['the same', 'the same', 'a new one', 'this vault\'s']) : 'the same';
    const newPassword = kind === 'a new one' ? this.newPassword() : kind === 'this vault\'s' ? this.device.password : undefined;
    if (newPassword) Household.count(`a password chosen for the new key: ${kind}`);
    this.say(`moves the account: ${purpose}, ${how} at ${at}${newPassword ? `, to ${newPassword}` : ''}`);
    this.server.forgetActivity(account);
    const before = this.server.vaultOf(account).keyId;
    const outcome = await runMove({
      purpose, password, newPassword, takeOver: true, signal: person.signal, sync: async () => {}, pace: { now: () => this.clock, wait: async () => {} },
    });
    await this.whenAnswered();
    this.server.before = this.server.after = undefined;
    const isClosed = points.isClosed;
    reset();
    const isMoved = this.server.vaultOf(account).keyId !== before;
    const isChanged = this.device.password !== passwordBefore;
    // Nobody named one for the new key, so it is the one that the account had at the end
    if (isMoved && !newPassword && this.device.changedFor === before) this.device.changedFor = this.server.vaultOf(account).keyId;
    await this.lookAtPassword(isMoved ? newPassword ?? password : this.old && !this.old.isSealed && isChanged ? this.device.password : undefined);
    await this.readKey(before);
    const end = outcome.state === 'stopped' ? outcome.reason : outcome.state;
    Household.count(`move ${how}: ${isClosed ? 'closed' : end}`);
    this.say(`  ${isClosed ? 'closed' : end}`);
    if (isClosed) await this.startAgain();
    else this.judgeMove(outcome, how, isChanged);
    // A move ends with a joining, and can be closed right after that
    await (await this.isIn() ? this.excuseFilesFromBefore() : this.excuseStrays());
    await this.lookAtTexts();
    if (!isClosed) await this.follow();
    if (how !== 'given up') return;
    const record = await syncRepository.getMove();
    const ended = record?.moveId ? await giveUpMove(record.moveId) : undefined;
    if (ended && !['gaveUp', 'committed'].includes(ended.state)) throw new Error(`it can't be given up: ${ended.state}`);
    if (ended) Household.count(`given up: ${ended.state}`);
    if (ended?.state === 'gaveUp') this.device.isMover = false;
  }

  /** An honest server and one key for all leave nothing behind, and nothing that has no name */
  private judgeMove(outcome: MoveOutcome, how: string, isChanged: boolean): void {
    if (outcome.state === 'stopped' && outcome.error) throw outcome.error;
    // What was typed when it began isn't the password any more
    const isToldSo = isChanged && ['needsPassword', 'wrongPassword'].includes((outcome.state === 'done' ? outcome.join : outcome).state);
    const isFine = isToldSo || (outcome.state === 'done' ? outcome.join.state === 'joined' || (outcome.join.state === 'stopped' && how !== 'well')
      : outcome.state === 'stopped' && (how === 'offline' ? outcome.reason === 'offline' : how === 'stopped' && outcome.reason === 'cancelled'));
    if (!isFine) throw new Error(`the move ends in ${JSON.stringify(outcome)}`);
  }

  /** The key that the account has now, as everybody gets it who knows the password */
  private async readKey(before: string): Promise<void> {
    const { keyId, wrappedKey, generation, blobs } = this.server.vaultOf(this.devices[0].account);
    if (keyId === before) return;
    const old = this.keys;
    this.keys = await deriveSyncKeys(await unwrapSyncKey(wrappedKey, this.accountPassword, ID(900), generation));
    if (this.keys.keyId !== keyId || old.keyId === keyId) throw new Error('the account has another key than it says');
    for (const [id, bytes] of blobs) await openBlob(this.keys, id, bytes);
  }

  /** Another device, which hasn't joined yet, deletes a note for good. Often somebody goes on writing in it at this one, before that or after */
  private async deleteWithoutSyncing(): Promise<void> {
    const { device } = this;
    const here = (await this.allNotes()).filter(({ deleted, locked, archived }) => !deleted && !locked && !archived);
    const open = new Set(await this.conflicts());
    const write = async (id: string) => {
      await this.use(device);
      this.pass(1000 + this.below(100_000));
      await this.leaveEditor(); // one can have been opened while the account was moved
      await this.openEditor(here.find(note => note.id === id));
      await this.type(device.editor!, 1);
      await this.leaveEditor();
      await this.syncInPeace();
    };
    await this.use(this.pick(this.devices.filter(each => each !== device)));
    const other = this.device;
    await this.leaveEditor();
    const note = await this.one(({ id, locked }) => !locked && !open.has(id) && here.some(each => each.id === id));
    if (!note) return this.use(device);
    const when = this.pick(['before', 'after', 'after', 'never']);
    if (when === 'before') await write(note.id);
    await this.use(other);
    this.pass(1000 + this.below(100_000));
    if (!note.deleted) await this.to(() => Promise.resolve(note), 'bins', id => noteService.deleteNote(id));
    await this.to(() => Promise.resolve(note), 'deletes for good', id => this.purge([id], () => noteService.permanentlyDeleteNote(id)));
    await this.lookAtTexts();
    Household.count(`a deletion before joining, with a change elsewhere ${when}`);
    if (when === 'after') await write(note.id);
    await this.use(device);
  }

  /** What is nowhere by now was lost in version 1, whose server takes a flag set on a note's first revision for newer than an edit that it never saw */
  private async excuseTexts(): Promise<void> {
    const { device } = this;
    const all = [await this.everyText(), ...this.devices.map(({ editor }) => editor?.held.content)].join('\n');
    await this.use(device);
    for (const typed of this.typed) if (!all.includes(typed.mark)) typed.isLostBefore = true;
  }

  /** What a sync is at a device that hasn't joined: version 1's, or as soon as the account was moved, joining */
  private async syncToday(): Promise<SealedOutcome> {
    const { generation, keyId } = this.device.account;
    const nothing = emptyOutcome();
    if (!this.old!.isSealed) {
      const { length } = this.server.requests;
      const { success, error } = await syncService.syncNow();
      if (!success) this.say(`can't sync: ${error}`);
      // Nothing of version 2, neither asked for nor stored
      const asked = this.server.requests.slice(length).filter(({ path }) => !path.startsWith('/api/v1/'));
      const stored = points.isClosed || this.device.isMover ? [] : [...await getDB().getAllKeys(STORES.SEALED_SYNC), ...await getDB().getAllKeys(STORES.SEALED_MOVE)];
      if (asked.length + stored.length > 0) throw new Error(`it hasn't joined, and yet: ${JSON.stringify([asked, stored])}`);
      await this.excuseStrays();
      return { ...nothing, ...(!success && { stopped: 'offline' }) };
    }
    Household.count('joining');
    const all = await this.allNotes();
    const holds = {
      'an unsent note': all.some(({ needsSync }) => needsSync), 'a conflict': (await this.conflicts()).length > 0, 'a held note': all.some(({ deletionHeld }) => deletionHeld),
      'a deletion to send': (await getDB().getAll(STORES.DELETIONS)).some(({ synced }) => !synced),
    };
    for (const [what, isHeld] of Object.entries(holds)) if (isHeld) Household.count(`joining with ${what}`);
    this.say('joins');
    const result = this.isMoving ? await join(this.accountPassword) : await joinWith({ syncKey: SYNC_KEY, generation, keyId });
    await this.excuseFilesFromBefore();
    if (result.state === 'joined') return result.sync;
    if (result.state !== 'stopped') throw new Error(`it can't join: ${result.state}`);
    Household.count(`joining stopped ${result.sync ? 'in the account' : 'before it was in'}`);
    return result.sync ?? { ...nothing, stopped: result.reason as SealedOutcome['stopped'], error: result.error };
  }

  // -------------------------------------------------------------- Chance

  private chance = (of: number) => this.roll() < of;
  private below = (count: number) => Math.floor(this.roll() * count);
  private pick = <T>(all: readonly T[]): T => all[this.below(all.length)];
  private some = <T>(all: readonly T[]): T[] => all.filter(() => this.chance(0.4));

  private pass(ms: number): void {
    this.clock += ms;
    vi.setSystemTime(this.clock);
  }

  private say(what: string): void {
    this.log.push(`${this.current?.name ?? '-'} ${what}`);
  }

  /** Text that is like no other */
  private text(): Typed {
    const typed: Typed = { mark: `<${++this.count}>`, at: this.clock, by: this.device.name, isSaved: false, isUnsaved: false, isCutOff: false, inHistoryOf: new Set(), seenIn: new Set(), isTaken: false, isTypedOver: false, isDeleted: false, deletedFrom: new Set(), isLeft: false, isHistoryLeft: false };
    this.typed.push(typed);
    return typed;
  }

  private tag = () => this.pick(['Work', 'work', 'home', 't:Titled', `tag ${this.below(4)}`]);

  // -------------------------------------------------------------- What people do

  private allNotes = (): Promise<Note[]> => getDB().getAll(STORES.NOTES);

  private async one(which: (note: Note) => boolean): Promise<Note | undefined> {
    const all = (await this.allNotes()).filter(which);
    return all.length ? this.pick(all) : undefined;
  }
  private live = () => this.one(({ deleted }) => !deleted);
  private editable = () => this.one(({ deleted, locked, archived }) => !deleted && !locked && !archived);
  private name = ({ id }: { id: string }) => id.slice(0, 4);

  private file = (kind = 'txt') => attachmentService.addAttachment(new File([`file ${++this.count}`], `${this.count}.${kind}`, { type: kind === 'txt' ? 'text/plain' : 'image/png' }));

  private readonly acts: Record<string, () => Promise<unknown>> = {
    write: async () => {
      const text = this.text();
      const attachments = this.chance(0.3) ? [await this.file()] : [];
      const note = await noteService.createNote(text.mark, this.chance(0.5) ? [this.tag()] : [], { attachments, ...(this.chance(0.2) && { color: 'red', pinned: true }) });
      this.say(`writes ${this.name(note)} ${text.mark}`);
    },
    draw: async () => {
      const text = this.text();
      const attachments = [await this.file('ink.png'), await this.file('ink.png')];
      const content = attachments.reduce((all, { id }, index) => withPageAppended(all, `Page ${index}`, id), text.mark);
      const note = await noteService.createNote(content, [], { attachments, syntaxLanguage: DRAWING_LANGUAGE });
      this.say(`draws ${this.name(note)} ${text.mark}`);
    },
    type: async () => {
      if (!this.device.editor) await this.openEditor();
      if (this.device.editor) await this.type(this.device.editor, this.chance(0.12) ? 20 + this.below(45) : 1 + this.below(3));
    },
    addFile: async () => this.editing(async editor => {
      const isDrawing = editor.held.syntaxLanguage === DRAWING_LANGUAGE;
      const file = await this.file(isDrawing ? 'ink.png' : 'txt');
      editor.held = { ...editor.held, attachments: [...editor.held.attachments, file] };
      if (isDrawing) editor.held.content = withPageAppended(editor.held.content, 'More', file.id);
      return `adds ${this.name(file)}`;
    }),
    removeFile: async () => {
      const had = (await this.files()).stored;
      let removed: string | undefined;
      await this.editing(async editor => {
        const [file] = editor.held.attachments;
        if (!file) return undefined;
        removed = file.data;
        editor.held = { ...editor.held, attachments: editor.held.attachments.slice(1), content: withPageRemoved(editor.held.content, file.id) };
        return `removes ${this.name(file)}`;
      });
      // The note can have gone up with it, and the file not yet. Then no device has what the others' note names
      if (!removed || !had.has(removed) || (await this.files()).stored.has(removed)) return;
      if (this.devices.some(each => each !== this.device && each.files.has(removed!))) return;
      if (!(this.old?.blobs.has(removed) || this.server.vaultOf(this.device.account).blobs.has(removed))) this.leftFiles.add(removed);
    },
    retag: async () => this.editing(async editor => {
      const tag = this.tag();
      editor.held = { ...editor.held, tags: editor.held.tags.includes(tag) ? editor.held.tags.filter(each => each !== tag) : [...editor.held.tags, tag] };
      return 'changes the tags of';
    }),
    wrap: async () => this.editing(async editor => {
      editor.held = { ...editor.held, wordWrap: !editor.held.wordWrap, showPreview: this.chance(0.5) };
      return 'changes the view of';
    }),
    leave: () => this.leaveEditor(),
    redraw: async () => {
      const note = await this.one(({ syntaxLanguage, deleted, locked, archived, attachments }) => syntaxLanguage === DRAWING_LANGUAGE && !deleted && !locked && !archived && attachments.length > 0);
      if (!note) return;
      await this.leaveEditor();
      const { id } = this.pick(note.attachments);
      this.say(`redraws ${this.name({ id })} of ${this.name(note)}`);
      await noteService.replaceAttachment(note.id, id, new File([`file ${++this.count}`], 'redrawn.ink.png', { type: 'image/png' }));
    },
    pin: () => this.to(this.live, 'pins', id => noteService.togglePin(id)),
    archive: () => this.to(this.live, 'archives', id => noteService.archiveNote(id)),
    unarchive: () => this.to(() => this.one(({ archived }) => archived), 'unarchives', id => noteService.unarchiveNote(id)),
    lock: () => this.to(this.live, 'locks', id => noteService.lockNote(id)),
    unlock: () => this.to(() => this.one(({ locked }) => locked), 'unlocks', id => noteService.unlockNote(id)),
    bin: () => this.to(() => this.one(({ deleted, locked }) => !deleted && !locked), 'bins', id => noteService.deleteNote(id)),
    restore: () => this.to(() => this.one(({ deleted }) => deleted), 'restores', id => noteService.restoreNote(id)),
    purge: () => this.to(() => this.one(({ deleted }) => deleted), 'deletes for good', id => this.purge([id], () => noteService.permanentlyDeleteNote(id))),
    duplicate: () => this.to(this.live, 'duplicates', async id => {
      // One that is still to come is fetched for it, or it isn't made at all
      const isLacking = await this.isLackingFiles(id);
      await noteService.duplicateNote(id).catch(error => {
        if (!isLacking) throw error;
        this.say('can\'t, as a file of it is still to come');
      });
    }),
    goBack: async () => {
      const note = await this.editable();
      const versions: NoteVersion[] = note ? await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', note.id) : [];
      if (!note || versions.length === 0) return;
      await this.leaveEditor();
      this.say(`goes back to a version of ${this.name(note)}`);
      const isBehind = (await syncRepository.getSealedDevice())?.generation !== this.server.vaultOf(this.device.account).generation;
      await noteService.restoreNoteVersion(note.id, this.pick(versions).versionKey).catch(error => {
        // The device that has the file may be one that hasn't joined, and in the middle of a sync none is fetched, nor
        // with a key that isn't the account's any more. The app says so, and nothing changes
        if (!(this.old || this.isSyncing || isBehind) || !(error instanceof Error) || !error.message.includes('could not be fetched')) throw error;
        this.say('can\'t yet, as a file of it is still to come');
        Household.count('went back to a version too early');
      });
    },
    combine: async () => {
      const chosen = await this.chosen(({ locked, archived }) => !locked && !archived);
      if (chosen.length < 2) return;
      this.say(`combines ${chosen.map(id => id.slice(0, 4))}`);
      await combineNotes(chosen, undefined, { mergeTags: this.chance(0.5) });
    },
    tagMany: async () => {
      const chosen = await this.chosen();
      this.say(`tags ${chosen.length}`);
      await (this.chance(0.7) ? addTagsToNotes : removeTagsFromNotes)(chosen, [this.tag()]);
    },
    colourMany: async () => {
      const chosen = await this.chosen();
      this.say(`colours ${chosen.length}`);
      await setColorForNotes(chosen, this.pick(['red', 'blue', '']) as 'red');
    },
    archiveMany: async () => {
      const chosen = await this.chosen();
      this.say(`archives ${chosen.length}`);
      await archiveNotes(chosen);
    },
    binMany: async () => {
      const chosen = await this.chosen();
      this.say(`bins ${chosen.length}`);
      await deleteNotes(chosen);
    },
    import: async () => {
      const strategy = this.pick<ImportStrategy>(['skip', 'replace', 'merge']);
      await this.leaveEditor();
      const note = this.chance(0.7) ? await this.editable() : undefined;
      const text = this.text();
      // Merged, it is a change of now, which no earlier deletion wins over
      const deletedAt = note && Math.max(...this.devices.map(({ waiting }) => waiting.get(note.id) ?? 0));
      text.isImported = strategy === 'replace' && (!!deletedAt || !await this.isIn());
      if (text.isImported && deletedAt && await this.isIn()) {
        Household.count('an import over a note whose deletion waits elsewhere');
        const under = (await this.textsHere()).filter(({ noteId }) => noteId === note.id);
        for (const typed of this.typed) if (typed.at > deletedAt && under.some(({ text: each }) => each.includes(typed.mark))) typed.isUnderImport = true;
      }
      const at = new Date(this.clock - this.below(60) * DAY).toISOString();
      const data = {
        version: '1.0', exportDate: at,
        notes: [{ ...(note && { id: note.id }), createdAt: at, modifiedAt: at, content: text.mark, tags: [this.tag()], pinned: false,
          attachments: this.chance(0.5) ? [{ filename: 'imported.txt', mimeType: 'text/plain', data: btoa(`file ${++this.count}`) }] : [] }],
      } as unknown as ExportData;
      this.say(`imports ${text.mark} over ${note ? this.name(note) : 'nothing'}, ${strategy}`);
      const { imported } = await importNotes(data, strategy);
      if (!imported) this.typed.splice(this.typed.indexOf(text), 1);
    },
    search: async () => {
      const [first, ...rest] = await savedSearches.getAll();
      const act = this.pick(['make', 'make', 'change', 'delete', 'sort']);
      this.say(`searches: ${act}`);
      if (act === 'make' || !first) await savedSearches.create(`search ${++this.count}`, '#work');
      else if (act === 'change') await savedSearches.update(first.id, { name: `search ${++this.count}` });
      else if (act === 'delete') await savedSearches.permanentDelete(first.id);
      else await savedSearches.reorder([...rest.map(({ id }) => id), first.id]);
    },
    settle: async () => {
      const [id] = await this.conflicts();
      if (id) await this.settle(id, true);
    },
    tidy: async () => {
      // What the app does as it starts, a month later for the bin
      this.pass(this.pick([1, 31]) * DAY);
      const bin = (await this.allNotes()).filter(({ deleted, binnedAt }) => deleted && binnedAt && Date.parse(binnedAt) < this.clock - 30 * DAY).map(({ id }) => id);
      this.say(`empties the bin of ${bin.length}`);
      // As it joins, that waits for the next time
      const isJoining = (await syncRepository.getSealedDevice())?.joinStage !== undefined;
      if (isJoining) {
        if (await noteService.purgeOldDeletedNotes() > 0) throw new Error('the bin was emptied while the device was joining');
        if (bin.length > 0) Household.count('a bin that wasn\'t emptied, as the device was joining');
      } else await this.purge(bin, () => noteService.purgeOldDeletedNotes());
    },
    backUp: async () => {
      await this.leaveEditor();
      this.say('backs up');
      this.device.backup = await createBatchedBackup();
      this.device.editedInBackup = new Set(this.device.edited);
      this.device.passwordInBackup = this.device.password;
    },
  };

  /** How much more often some of it is done */
  private readonly often: Record<string, number> = { type: 9, write: 3, draw: 2, leave: 3, settle: 5, bin: 2, redraw: 2, addFile: 2, restore: 2, purge: 2 };

  private async act(name?: string): Promise<void> {
    const all = Object.keys(this.acts).flatMap(each => Array<string>(this.often[each] ?? 1).fill(each));
    const chosen = name ?? this.pick(all);
    Household.count(chosen);
    this.pass(1000 + this.below(100_000));
    await this.changing(this.acts[chosen]);
    await this.lookAtTexts();
    // In the middle of a sync, that is still to clear up
    if (!this.isSyncing) await this.lookForLeaks();
  }

  /** What a person does, so that it is known which notes that changed */
  private async changing<Result>(act: () => Promise<Result>): Promise<Result> {
    const spell = ({ contentHash, modifiedAt, pinned, archived, locked, color }: Note) => JSON.stringify([contentHash, modifiedAt, pinned, archived, locked, color]);
    const before = new Map((await this.allNotes()).map(note => [note.id, note]));
    try {
      return await act();
    } finally {
      for (const note of await this.allNotes()) {
        const was = before.get(note.id);
        if (was && (spell(was) === spell(note) || this.isOnlyBinning(was, note))) continue;
        this.device.edited.add(note.id);
        const change = `${note.id} ${note.modifiedAt}`;
        this.changes.set(note.id, (this.changes.get(note.id) ?? new Set()).add(change));
        this.device.known.set(note.id, (this.device.known.get(note.id) ?? new Set()).add(change));
        if (this.isUnseen.has(note.id)) this.isUnseen.set(note.id, true);
        // With version 1, not every change shows in the hash
        if (!await this.isIn()) this.deletedAs.delete(note.id);
      }
      await this.seeChanges();
      await this.forgetTaken();
    }
  }

  /** Who sees a state of a note has seen all that it was made from */
  private async seeChanges(): Promise<void> {
    for (const { id, modifiedAt } of await this.allNotes()) {
      const known = this.device.known.get(id) ?? new Set<string>();
      const state = `${id} ${modifiedAt}`;
      const all = this.changesIn.get(state) ?? new Set(known);
      this.changesIn.set(state, all);
      this.device.known.set(id, new Set([...known, ...all]));
    }
  }

  private isOnlyBinning = (was: Note, is: Note) => !was.deleted && is.deleted && was.content === is.content && !this.device.edited.has(is.id);

  /** What a server took is for everybody to see */
  private async forgetTaken(): Promise<void> {
    for (const id of this.device.edited) {
      const note = await getDB().get(STORES.NOTES, id) as Note | undefined;
      if (!note || !isUnsent(note, await syncRepository.getNoteSyncMetadata(id) ?? undefined)) this.device.edited.delete(id);
    }
  }

  /** What the notes here say, and said before, and what is in their history */
  private async lookAtTexts(): Promise<void> {
    await this.seeChanges();
    const versions = await getDB().getAll(STORES.NOTE_VERSIONS) as NoteVersion[];
    for (const { noteId, content } of versions) {
      const text = await this.openText(content);
      for (const typed of this.typed) if (text.includes(typed.mark)) { typed.inHistoryOf.add(noteId); typed.seenIn.add(noteId); }
    }
    const histories: Device['histories'] = new Map();
    for (const { noteId, content } of versions) {
      const text = await this.openText(content);
      const had = histories.get(noteId) ?? new Set<Typed>();
      for (const typed of this.typed) if (text.includes(typed.mark)) had.add(typed);
      histories.set(noteId, had);
    }
    const now: Device['texts'] = new Map();
    for (const { id, content, modifiedAt } of await this.allNotes()) {
      // The last is the one that made this state. An import has the date that its file gives
      const change = [...this.changesIn.get(`${id} ${modifiedAt}`) ?? []].at(-1);
      now.set(id, { text: await this.openText(content), changedAt: Date.parse(change?.slice(id.length + 1) ?? modifiedAt) });
    }
    for (const [id, { text }] of now) for (const typed of this.typed) if (text.includes(typed.mark)) typed.seenIn.add(id);
    // Seen again, it has to stay from here on, or go for a reason of its own
    for (const typed of this.typed) if (typed.isTakenBefore && [...now.values()].some(({ text }) => text.includes(typed.mark))) typed.isTakenBefore = false;
    for (const [id, { text, changedAt }] of this.device.texts) {
      // What somebody else brought back after that deletion takes its place at once
      const isReplaced = now.has(id) && !this.device.edited.has(id);
      if ((now.has(id) && !isReplaced) || this.device.deleted.has(id)) continue;
      const deleted = this.deletedBefore.get(id);
      const isBefore = deleted !== undefined && changedAt <= deleted;
      for (const typed of this.typed) {
        if (!text.includes(typed.mark) || now.get(id)?.text.includes(typed.mark)) continue;
        // What was typed after the deletion has a later date than that, unless a file gave it one
        const isLater = isBefore && typed.at > deleted;
        if (isBefore && (!isLater || typed.isImported)) {
          typed.isTakenBefore = true;
          if (isLater) Household.count('an import that lost to an earlier deletion, as its file has an older date');
        } else if ((isLater || !isReplaced) && typed.by === this.device.name) typed.isTaken = true;
      }
    }
    for (const [id, had] of this.device.histories) {
      if (!now.has(id)) continue;
      for (const typed of had) if (!histories.get(id)?.has(typed)) this.faults.push(`${typed.mark} went from the history of ${id.slice(0, 4)} on ${this.device.name}`);
    }
    this.device.histories = histories;
    this.device.files = (await this.files()).stored;
    this.device.texts = now;
    this.device.chains = new Map((await this.allNotes()).map(({ id, contentHash, hashChain = [] }) => [id, [...(contentHash ? [contentHash] : []), ...hashChain]]));
  }

  /** Nothing that a person does, nor a sync that got to its end, leaves a file that nothing names any more */
  private async lookForLeaks(): Promise<void> {
    if (!await this.isIn()) return this.excuseStrays();
    const { named, stored } = await this.files();
    const left = [...stored].filter(id => !named.has(id) && !this.device.strays.has(id));
    if (left.length === 0) return;
    this.say(`has files that nothing names: ${left.map(id => id.slice(0, 4))}`);
    this.leaks.push(...left.map(id => `${this.device.name} ${id}`));
  }

  /** Until then it is as in today's app, and that leaves some */
  private isIn = async () => !this.old || await syncRepository.isJoined();

  private async excuseStrays(): Promise<void> {
    const { named, stored } = await this.files();
    for (const id of stored) if (!named.has(id)) this.device.strays.add(id);
  }

  /**
   * As a device joins. Whether the server has a file that came before isn't known until this device
   * has sent it, and the other side of a conflict isn't its own to send. So it stays, as what
   * may be the only copy, also when the conflict is over.
   */
  private async excuseFilesFromBefore(): Promise<void> {
    await this.excuseStrays();
    const known = new Set((await getDB().getAllKeys(STORES.SEALED_SYNC)).map(String));
    for (const id of (await this.files()).stored) if (!known.has(sentKey('file', id))) this.device.strays.add(id);
  }

  private async to(find: () => Promise<Note | undefined>, what: string, act: (id: string) => Promise<unknown>): Promise<void> {
    const note = await find();
    if (!note) return;
    this.say(`${what} ${this.name(note)}`);
    await this.changing(() => act(note.id));
    await this.follow();
  }

  private async isLackingFiles(id: string): Promise<boolean> {
    const { stored } = await this.files();
    return ((await getDB().get(STORES.NOTES, id)) as Note).attachments.some(({ data }) => !stored.has(data));
  }

  /** Several of the notes in the list */
  private async chosen(which: (note: Note) => boolean = () => true): Promise<string[]> {
    await this.leaveEditor();
    notes.set(await noteService.getAllNotes());
    return this.some(get(notes).filter(note => !note.deleted && which(note))).map(({ id }) => id);
  }

  async conflicts(): Promise<string[]> {
    const states = await getDB().getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[];
    return states.filter(state => state.noteId && isInConflict(state)).map(({ noteId }) => noteId);
  }

  async settle(id: string, isDuring = false): Promise<void> {
    const info = await getConflictInfo(id);
    if (!info) return;
    const ways = { mine: resolveKeepMine, theirs: resolveKeepServer, both: resolveKeepBoth, ...(info.offersBothDrawings && { drawings: resolveKeepBothDrawings }) };
    const way = this.pick(Object.keys(ways) as (keyof typeof ways)[]);
    Household.count(`settle ${way}`);
    if (this.isSyncing) Household.count('settled during a sync');
    this.say(`settles ${id.slice(0, 4)}: ${way}`);
    try {
      await this.changing<unknown>(() => ways[way]!(id, info.side));
    } catch (error) {
      // The app says so, and the conflict stays. At the end every file is there
      if (!isDuring || !(error instanceof Error) || !error.message.includes('could not be fetched')) throw error;
      this.say('can\'t yet, as a file of it is still to come');
      Household.count('settled too early');
    }
    await this.follow();
  }

  /** Delete notes for good, with every text that this device has of them */
  private async purge(ids: string[], act: () => Promise<unknown>): Promise<void> {
    const seen = (await this.textsHere()).filter(({ noteId }) => ids.includes(noteId));
    const files = (await this.files()).stored;
    for (const id of ids) {
      this.undecided.delete(id);
      const state = await syncRepository.getNoteSyncMetadata(id);
      if (!isInConflict(state) || !state?.conflictData) continue;
      const { serverContentHash, serverContent } = state.conflictData;
      this.undecided.set(id, { hash: serverContentHash, text: await this.openText(serverContent) });
    }
    await act();
    const gone = [];
    for (const id of ids) if (await getDB().getKey(STORES.NOTES, id) === undefined) gone.push(id);
    if (gone.length < ids.length) throw new Error('a note is still there after it was deleted for good');
    // A copy, a combined note or an open editor can have a text of it too, and nobody deleted that
    const left = await this.textsHere();
    for (const typed of this.typed) {
      const notesWith = (texts: typeof seen) => texts.filter(({ text }) => text.includes(typed.mark)).map(({ noteId }) => noteId);
      const from = notesWith(seen);
      if (from.length === 0) continue;
      from.forEach(id => typed.deletedFrom.add(id));
      if (this.device.editor?.held.content.includes(typed.mark)) continue;
      const others = notesWith(left);
      if (others.length === 0) typed.isDeleted = true;
      else if (others.every(id => typed.deletedFrom.has(id))) typed.deletedAfter = others;
    }
    const isIn = await this.isIn();
    if (!isIn) {
      // Version 1 doesn't send the files of old versions, so this may have been the only copy
      const { stored } = await this.files();
      for (const id of files) if (!stored.has(id) && !this.old!.blobs.has(id)) this.leftFiles.add(id);
    }
    for (const id of ids) {
      this.deleted.add(id);
      if (!isIn) { this.deletedBefore.set(id, this.clock); this.device.waiting.set(id, this.clock); }
      this.device.edited.delete(id);
      this.deletedAt.set(id, this.clock);
      const known = this.device.known.get(id);
      // One whose answer was lost goes up again as a change, also if whoever deleted it had it from the server
      this.isUnseen.set(id, [...this.changes.get(id) ?? []].some(change => !known?.has(change)) || this.devices.some(({ edited }) => edited.has(id)));
      this.device.deleted.add(id);
      this.deletedAs.set(id, new Set(this.device.chains.get(id)));
    }
  }

  // -------------------------------------------------------------- The editor

  private listenTo(editor: Editor): void {
    editor.stop = registerPendingSave(async () => { await this.save(editor); });
  }

  private async openEditor(chosen?: Note): Promise<void> {
    const note = chosen ?? await this.editable();
    if (!note) return;
    const shown = (await noteService.getNote(note.id))!;
    const editor: Editor = {
      session: new EditorSession(shown, { read: () => editor.held, write: state => { editor.held = state; } }),
      queue: createSaveQueue(), held: stateOf(shown), fresh: [], isSaving: false, stop: () => {},
    };
    this.device.editor = editor;
    this.listenTo(editor);
    this.say(`opens ${this.name(note)}`);
  }

  private save = (editor: Editor) => editor.queue(async () => {
    editor.isSaving = true;
    try {
      const { noteId } = editor.session;
      const saved = await this.changing(() => editor.session.save());
      if (saved?.isNew) {
        this.say(`goes on in a new note ${this.name(saved.note)}`);
        const old = await getDB().get(STORES.NOTES, noteId) as Note | undefined;
        Household.count(`typed on in a new note, as the other was ${old ? 'locked or archived' : 'deleted'}`);
      }
      this.noteSaved(editor);
    } finally {
      editor.isSaving = false;
    }
  });

  /** After a save that wasn't cut short: from here on, closing the app is no excuse for what the editor holds */
  private noteSaved({ session, held, fresh }: Editor): void {
    if (points.isClosed || session.hasUnsaved) return;
    for (const typed of fresh) if (held.content.includes(typed.mark)) typed.isSaved = true;
  }

  /** The lines of its pages stay, and the text is another */
  private async type(editor: Editor, saves: number): Promise<void> {
    if (saves > 50) Household.count('a sitting longer than a chain');
    for (let n = 0; n < saves; n++) {
      const text = this.text();
      const pages = editor.held.content.split('\n').filter(line => line.startsWith('![')).join('\n');
      const isKeeping = this.chance(0.3);
      const before = editor.held.content;
      editor.held = { ...editor.held, content: isKeeping ? `${editor.held.content}\n${text.mark}` : [text.mark, pages].filter(Boolean).join('\n') };
      if (n === 0) this.say(`types ${text.mark}${saves > 1 ? ` and ${saves - 1} more` : ''} in ${editor.session.noteId.slice(0, 4)}`);
      if (!isKeeping) {
        // Only what the person had in front of them. A text that had gone from there was lost
        const over = this.typed.filter(({ mark }) => before.includes(mark));
        for (const typed of editor.fresh.splice(0)) if (over.includes(typed)) typed.isTypedOver = true;
        for (const typed of over) if (!typed.isTypedOver && !typed.inHistoryOf.size) typed.overLater ??= this.whyWithoutVersion(typed);
      }
      editor.fresh.push(text);
      // The last may be still to be saved when something else happens
      if (n < saves - 1 || this.chance(0.7)) await this.save(editor);
    }
  }

  /** Why no version was made of a text by now. No reason, and it has to be somewhere */
  private whyWithoutVersion({ mark, by, isCutOff, isHistoryLeft }: Typed): Typed['overLater'] {
    if (isCutOff) return 'a sitting that the app ended';
    if (isHistoryLeft) return 'a version that went with a lost device';
    const isOpenElsewhere = this.devices.some(({ name, editor }) => name === by && editor !== this.device.editor && editor?.held.content.includes(mark));
    return isOpenElsewhere ? 'another device\'s sitting' : undefined;
  }

  private async editing(change: (editor: Editor) => Promise<string | undefined>): Promise<void> {
    if (!this.device.editor) await this.openEditor();
    const { editor } = this.device;
    if (!editor) return;
    const what = await change(editor);
    if (!what) return;
    this.say(`${what} ${editor.session.noteId.slice(0, 4)}`);
    await this.save(editor);
  }

  /** Something else changed the note that is open */
  private async follow(): Promise<void> {
    const { editor } = this.device;
    if (!editor) return;
    const isThere = await noteService.getNote(editor.session.noteId);
    if (isThere && !isThere.deleted && !isThere.locked && !isThere.archived) {
      // It saves what is unsaved first
      await editor.queue(() => this.changing(() => editor.session.refresh()));
      this.noteSaved(editor);
    } else await this.leaveEditor();
  }

  async leaveEditor(): Promise<void> {
    const { editor } = this.device;
    if (!editor) return;
    this.say(`leaves ${editor.session.noteId.slice(0, 4)}`);
    await this.save(editor);
    editor.stop();
    this.device.editor = undefined;
    // Version 1 marks the note as changed with it, and nothing tells that from a note that was taken out of the bin
    await this.changing(() => noteService.keepClosingVersion(editor.session.noteId));
  }

  // -------------------------------------------------------------- Syncing

  /** @returns What came of it, for the caller to judge */
  async sync(): Promise<SealedOutcome> {
    const isIn = !this.old || await syncRepository.isJoined();
    const isJoining = isIn && (await syncRepository.getSealedDevice())?.joinStage !== undefined;
    let outcome = isIn ? await syncSealed(this.device.account) : await this.syncToday();
    if (this.isMoving && (outcome.stopped === 'needsKey' || outcome.stopped === 'committed')) {
      // The account has been given another key. This device may have made it, and been closed before it was in
      Household.count('joining with another key');
      const result = await join(this.accountPassword);
      await this.excuseFilesFromBefore();
      if (result.state === 'joined') outcome = result.sync;
      else if (result.state !== 'stopped') throw new Error(`it can't join again: ${result.state}`);
      else outcome = result.sync ?? { ...emptyOutcome(), stopped: result.reason as SealedOutcome['stopped'], error: result.error };
    }
    if (isJoining) await this.excuseFilesFromBefore();
    if (!points.isClosed && await this.isIn() && !(await syncRepository.getSealedDevice())?.joinStage) this.device.waiting.clear();
    await this.lookAtPassword();
    await this.forgetTaken();
    if (!points.isClosed && !outcome.stopped) await this.lookForLeaks();
    await this.lookAtTexts();
    if (outcome.error && !points.isClosed) throw outcome.error;
    return outcome;
  }

  /** One that nothing gets in the way of */
  async syncInPeace(): Promise<SealedOutcome> {
    this.pass(1000);
    this.server.before = this.server.after = undefined;
    const outcome = await this.sync();
    this.judge(outcome);
    if (outcome.stopped) throw new Error(`it stopped: ${outcome.stopped}`);
    await this.lookAtSentFiles();
    await this.follow();
    return outcome;
  }

  /** A version goes up with its files, whatever its note waits for */
  private async lookAtSentFiles(): Promise<void> {
    const { stored } = await this.files();
    const { blobs } = this.server.vaultOf(this.device.account);
    for (const body of (await this.onServer()).values()) {
      const lacking = body.type === 'version' ? body.attachments.filter(({ id }) => stored.has(id) && !blobs.has(id)) : [];
      if (lacking.length) throw new Error(`a version is there without its files: ${lacking.map(({ id }) => id)}`);
    }
  }

  /** An honest server is never accused of anything */
  private judge({ lostByServer, unverified, heldBack, nameless }: SealedOutcome): void {
    const trouble = Object.entries({ lostByServer, unverified, heldBack }).filter(([, list]) => list.length > 0);
    if (trouble.length || nameless) throw new Error(`an honest server is accused: ${JSON.stringify(Object.fromEntries(trouble))}`);
  }

  private async syncSomehow(): Promise<void> {
    const how = this.pick(['well', 'well', 'offline', 'closed', 'meanwhile', 'meanwhile']);
    this.pass(1000);
    const at = 1 + this.below(40);
    if (how === 'well') {
      this.say('syncs');
      await this.syncInPeace();
      return;
    }
    let isDone = false;
    if (how === 'offline') {
      const lost = () => { if (this.chance(0.25)) throw new TypeError('lost'); return Promise.resolve(undefined); };
      this.server.before = lost;
      this.server.after = lost;
    } else if (how === 'closed') {
      closeAt(at);
    } else {
      this.server.after = async () => { await points.pass?.('request'); return undefined; };
      let left = at;
      points.pass = async () => {
        // In the middle of a save of the editor's, the next would wait for that, and it for this
        if (--left > 0 || this.device.editor?.isSaving) return;
        points.pass = undefined;
        isDone = true;
        this.say('(meanwhile)');
        this.isSyncing = true;
        await this.act();
        this.isSyncing = false;
      };
    }
    this.say(`syncs ${how}${how === 'offline' ? '' : ` at ${at}`}`);
    const outcome = await this.sync();
    await this.whenAnswered();
    this.server.before = this.server.after = undefined;
    const isClosed = points.isClosed;
    reset();
    Household.count(`sync ${isDone || isClosed || how === 'offline' ? how : 'well'}`);
    if (!isClosed) {
      if (outcome.stopped) await this.excuseStrays();
      // A file whose upload had no answer in three syncs waits for a day, and the person is told
      const waiting = how === 'offline' ? outcome.heldBack.filter(({ kind, reason }) => kind === 'file' && reason === 'offline') : [];
      this.judge({ ...outcome, heldBack: outcome.heldBack.filter(held => !waiting.includes(held)) });
      if (waiting.length > 0) {
        this.say('has a file that waits for a day');
        Household.count('a file that waits for a day');
        this.pass(DAY + 1000);
      }
      await this.follow();
      return;
    }
    await this.startAgain();
  }

  /** The app was closed. What was typed had been saved, or it is lost with the page */
  private async startAgain(): Promise<void> {
    await this.unlock();
    await this.excuseStrays();
    const { editor } = this.device;
    if (!editor) return;
    editor.stop();
    this.device.editor = undefined;
    const kept = (await this.textsHere()).map(({ text }) => text).join('\n');
    for (const typed of editor.fresh) if (!typed.isSaved && !kept.includes(typed.mark)) typed.isUnsaved = true;
    this.cutOff(editor);
  }

  private cutOff({ held }: Editor): void {
    for (const typed of this.typed) if (held.content.includes(typed.mark)) typed.isCutOff = true;
  }

  /** The device is lost, or its browser's data was cleared, and an old backup is put in a new vault */
  private async restoreBackup(): Promise<void> {
    const { device } = this;
    if (!device.backup) return;
    this.say('gets its backup back');
    Household.count('backup restored');
    const here = [...(await this.textsHere()).map(({ text }) => text), device.editor?.held.content].join('\n');
    const historyHere = await this.historyHere();
    const { stored } = await this.files();
    // What was deleted there and hadn't gone up by now is in the backup again, and nobody knows that it was deleted
    for (const { id, synced } of await getDB().getAll(STORES.DELETIONS)) if (!synced) { this.deletedAs.delete(id); this.isUnseen.delete(id); }
    if (device.editor) this.cutOff(device.editor);
    device.editor?.stop();
    device.editor = undefined;
    closeDB();
    device.factory = new IDBFactory();
    device.texts = new Map();
    device.strays = new Set();
    device.deleted = new Set();
    device.edited = new Set(device.editedInBackup);
    for (const id of device.edited) if (this.isUnseen.has(id)) this.isUnseen.set(id, true);
    device.known = new Map();
    device.chains = new Map();
    device.histories = new Map();
    device.waiting = new Map();
    device.isMover = false;
    device.password = device.passwordInBackup!;
    device.passwords = new Set([device.password]);
    this.current = undefined;
    await this.use(device);
    await restoreFromBackup(device.backup, device.keyBytes);
    await this.setUp();
    const elsewhere = await this.everyText();
    const history = await this.everyHistory();
    const files = new Set(this.server.vaultOf(device.account).blobs.keys());
    for (const each of this.devices) {
      await this.use(each);
      for (const id of (await this.files()).stored) files.add(id);
    }
    await this.use(device);
    for (const typed of this.typed) {
      if (here.includes(typed.mark) && !elsewhere.includes(typed.mark)) typed.isLeft = true;
      const has = (text: string | undefined) => !!text?.includes(typed.mark);
      if (![...historyHere.values()].some(has)) continue;
      // It may be in the note still, as one that no history had, or in the history of another
      for (const id of typed.inHistoryOf) if (has(historyHere.get(id)) && !has(history.get(id))) typed.inHistoryOf.delete(id);
      if (![...history.values()].some(has)) typed.isHistoryLeft = true;
    }
    for (const id of stored) if (!files.has(id)) this.leftFiles.add(id);
  }

  // -------------------------------------------------------------- A run

  /** Everybody goes about their day. One of them may be switched off for most of it */
  async liveOn(steps: number): Promise<void> {
    const away = this.chance(0.4) ? this.pick(this.devices) : undefined;
    const isBack = 2 + this.below(steps);
    // There is something to start with, and all have it
    await this.use(this.devices[0]);
    for (const name of ['write', 'write', 'write', 'draw', 'search']) await this.act(name);
    for (const each of this.devices) {
      await this.use(each);
      await this.syncInPeace();
    }
    let device = this.devices[0];
    const isMoved = this.old ? this.below(steps) : -1;
    const isReplaced = this.isMoving ? [this.below(steps), this.below(2 * steps)] : [];
    for (let step = 0; step < steps; step++) {
      // People stay at a device for a while
      if (step === 0 || this.chance(0.35)) device = this.pick(this.devices);
      if (device === away && step > 2 && step < isBack) device = this.devices.find(each => each !== away)!;
      await this.use(device);
      if (step === isMoved) {
        await (this.isMoving ? this.moveThemselves() : this.move());
        if (this.chance(0.4)) await this.deleteWithoutSyncing();
      }
      if (isReplaced.includes(step) && !(this.old && !this.old.isSealed)) await this.moveThemselves();
      if (this.chance(0.35)) await this.syncSomehow();
      else if (this.chance(0.03)) await this.restoreBackup();
      else if (this.chance(0.04)) await this.closeWhileTyping(this.devices.filter(each => each !== device && each !== away));
      else await this.act();
    }
  }

  /** Another device locks or archives the note that is open here, and that comes down as somebody types */
  private async closeWhileTyping(others: Device[]): Promise<void> {
    const { device } = this;
    if (others.length === 0) return;
    if (!device.editor) await this.openEditor();
    await this.syncInPeace();
    const id = device.editor?.session.noteId;
    if (!id) return;
    await this.use(this.pick(others));
    await this.syncInPeace();
    const there = await getDB().get(STORES.NOTES, id) as Note | undefined;
    if (!there || there.deleted || there.locked || there.archived || (await this.conflicts()).includes(id)) return this.use(device);
    const isLocking = this.chance(0.5);
    await this.to(() => Promise.resolve(there), isLocking ? 'locks' : 'archives', () => isLocking ? noteService.lockNote(id) : noteService.archiveNote(id));
    await this.syncInPeace();

    await this.use(device);
    let left = 1 + this.below(30);
    let isTyped = false;
    const type = async () => {
      points.pass = undefined;
      isTyped = true;
      if (device.editor) await this.type(device.editor, 1);
    };
    points.pass = async () => { if (--left <= 0 && !device.editor?.isSaving) await type(); };
    this.say('syncs as somebody types');
    Household.count('a lock or an archive elsewhere while a page is open');
    await this.syncInPeace();
    if (!isTyped) await type();
    await this.follow();
    await this.lookAtTexts();
  }

  /** Everybody syncs until there is nothing left, and settles what was left open */
  async settleDown(): Promise<void> {
    for (const device of this.devices) {
      await this.use(device);
      this.pass(1000);
      await this.leaveEditor();
    }
    for (let left = 8; ; left--) {
      await this.syncAll();
      let isSettled = true;
      for (const device of this.devices) {
        await this.use(device);
        for (const id of await this.conflicts()) {
          isSettled = false;
          await this.settle(id);
          await this.syncInPeace();
        }
        for (const { id, deletionHeld } of await this.allNotes()) {
          if (!deletionHeld) continue;
          isSettled = false;
          this.say(`decides about ${id.slice(0, 4)}, which is held`);
          Household.count('a note held in the bin');
          await this.changing(() => noteService.restoreNote(id));
          await this.syncInPeace();
        }
      }
      if (isSettled) return;
      if (left === 0) throw new Error('the conflicts never end');
    }
  }

  /** Long enough for everybody to pull the whole account again */
  async aMonthLater(): Promise<void> {
    this.pass(31 * DAY);
    await this.syncAll();
  }

  private async syncAll(): Promise<void> {
    for (let left = 8; ; left--) {
      let isQuiet = true;
      for (const device of this.devices) {
        await this.use(device);
        const { pushed, pulled } = await this.syncInPeace();
        this.say(`syncs at the end: ${pushed} up, ${pulled} down`);
        isQuiet &&= pushed + pulled === 0;
      }
      if (isQuiet) return;
      if (left === 0) throw new Error('the syncing never ends');
    }
  }

  // -------------------------------------------------------------- What is where

  private readonly opened = new Map<string, string>();
  private async openText(text: string): Promise<string> {
    const known = this.opened.get(text) ?? await cryptoService.decryptText(JSON.parse(text), requireMasterKey());
    this.opened.set(text, known);
    return known;
  }

  /** Every text on this device, by its note: in it, in its history, or on the other side of its conflict */
  private async textsHere(): Promise<{ noteId: string; text: string }[]> {
    const db = getDB();
    const states = (await db.getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[]).filter(({ conflictData }) => conflictData?.serverContent);
    const notes = await this.allNotes();
    const versions = await db.getAll(STORES.NOTE_VERSIONS) as NoteVersion[];
    // All is read by now: a text that doesn't open while nobody listens yet would end the whole run
    return Promise.all([
      ...notes.map(async ({ id, content }) => ({ noteId: id, text: await this.openText(content) })),
      ...versions.map(async ({ noteId, content }) => ({ noteId, text: await this.openText(content) })),
      ...states.map(async ({ noteId, conflictData }) => ({ noteId, text: await this.openText(conflictData!.serverContent) })),
    ]);
  }

  /** Those that are nowhere, and should be somewhere */
  async lostTexts(): Promise<string[]> {
    const texts = await this.everyText();
    const history = [...(await this.everyHistory()).values()].join('\n');
    const there = await this.onServer();
    const lost: string[] = [];
    for (const typed of this.typed) {
      if (typed.isLostBefore) {
        if (!typed.isDeleted && !typed.isTypedOver && !typed.isUnsaved && !typed.isLeft) Household.count('a text that version 1 lost');
        continue;
      }
      // A history goes with its note, also if the note is back. Nothing else takes a text out of one
      const isWithNote = [...typed.inHistoryOf].every(id => this.deleted.has(id));
      if (!isWithNote && !typed.isHistoryLeft && !history.includes(typed.mark)) {
        lost.push(`${typed.mark}, which was in a history`);
        continue;
      }
      if (typed.isDeleted || typed.isUnsaved || typed.isLeft || texts.includes(typed.mark)) continue;
      if (typed.isUnderImport && typed.inHistoryOf.size > 0) {
        Household.count('a text that went with its note, by a deletion older than an import over it');
        continue;
      }
      if (typed.isTakenBefore) {
        Household.count('a text that went with its note, by a deletion from before they joined');
        continue;
      }
      // Unless one of those notes came back
      if (typed.deletedAfter?.every(id => there.get(`note ${id}`)?.type === 'deletion')) {
        Household.count('a text whose notes were deleted for good at several devices');
        continue;
      }
      if (typed.inHistoryOf.size > 0) {
        // Whether or not all of it had come to the device that deleted it
        // If a third device brings the note back, it has none of the versions that it never got
        const isGone = [...typed.inHistoryOf].every(id => there.get(`note ${id}`)?.type === 'deletion' || (this.deletedAt.get(id) ?? 0) > typed.at);
        // Whoever deleted each note that ever had it had seen all of its changes, this one too, and may have typed over it
        const isKnown = [...typed.seenIn].every(id => there.get(`note ${id}`)?.type === 'deletion' && this.isUnseen.get(id) === false);
        if (typed.isTaken && isKnown) Household.count('an old version of somebody else\'s, that went with a note');
        else if (isGone && !typed.isTaken) Household.count('an old version that went with a note, unseen by who deleted it');
        else lost.push(`${typed.mark}, which was in a history`);
      } else if (typed.overLater) Household.count(`typed over: ${typed.overLater}`);
      else if (!typed.isTypedOver) lost.push(typed.mark);
    }
    return lost;
  }

  /**
   * Notes that were deleted for good and are back, although nobody had changed them unseen by who deleted
   * them, nor took them out of the bin since. By its token alone one wouldn't be found that a device sent as a change.
   * One that was deleted in the middle of a conflict may come back as the other side of it, or as what was made of that
   */
  async broughtBack(): Promise<string[]> {
    return [...await this.onServer()].flatMap(([name, body]) =>
      body.type === 'note' && !body.deleted && !this.isUndecided(body) && (this.isUnseen.get(body.id) === false || (body.contentHash && this.deletedAs.get(body.id)?.has(body.contentHash))) ? [name] : []);
  }

  private isUndecided({ id, content, contentHash, hashChain = [] }: NoteBody): boolean {
    const theirs = this.undecided.get(id);
    if (!theirs) return false;
    return theirs.hash ? contentHash === theirs.hash || hashChain.includes(theirs.hash) : content === theirs.text;
  }

  /** What version 1's server has, until the account is moved */
  private onOldServer = async (held: Iterable<{ content: string }>): Promise<string[]> =>
    this.old && !this.old.isSealed ? Promise.all([...held].map(({ content }) => this.openText(content))) : [];

  private async everyText(): Promise<string> {
    const all = [...await this.onOldServer(this.old?.notes.values() ?? []), ...await this.onOldServer(this.old?.versions.values() ?? [])];
    for (const device of this.devices) {
      await this.use(device);
      all.push(...(await this.textsHere()).map(({ text }) => text));
    }
    for (const body of (await this.onServer()).values()) if ('content' in body) all.push(body.content);
    return all.join('\n');
  }

  /** All that the history of each note on this device says */
  private async historyHere(): Promise<Map<string, string>> {
    const all = new Map<string, string>();
    for (const { noteId, content } of await getDB().getAll(STORES.NOTE_VERSIONS) as NoteVersion[]) addText(all, noteId, await this.openText(content));
    return all;
  }

  /** The same, on any device or at the server */
  private async everyHistory(): Promise<Map<string, string>> {
    const all = new Map<string, string>();
    const old = [...this.old?.versions.values() ?? []];
    (await this.onOldServer(old)).forEach((text, n) => addText(all, old[n].noteId, text));
    for (const device of this.devices) {
      await this.use(device);
      for (const [id, text] of await this.historyHere()) addText(all, id, text);
    }
    for (const body of (await this.onServer()).values()) if (body.type === 'version') addText(all, body.noteId, body.content);
    return all;
  }

  /** What the server holds, opened, by `kind id` */
  async onServer(): Promise<Map<string, Body>> {
    const all = new Map<string, Body>();
    for (const [name, { item }] of this.server.vaultOf(this.devices[0].account).items) {
      const opened = await openSealed({ ...item, data: new Uint8Array(base64ToArrayBuffer(item.data)) } as SealedItem as Parameters<typeof openSealed>[0], this.keys);
      if (!opened.ok) throw new Error(`the server's ${name} doesn't open: ${opened.refusal.reason}`);
      all.set(name, opened.body);
    }
    return all;
  }

  /** The same of this device, but for what it never sends */
  async bodies(): Promise<Map<string, Body>> {
    const db = getDB();
    const all = new Map<string, Body>();
    for (const note of await this.allNotes()) all.set(`note ${note.id}`, asRead(await bodyOfNote(note, this.keys)));
    for (const version of await db.getAll(STORES.NOTE_VERSIONS) as NoteVersion[]) {
      if (!version.versionKey.includes(':local:')) all.set(`version ${version.versionKey}`, asRead(await bodyOfVersion(version, this.keys)));
    }
    for (const search of await db.getAll(STORES.SAVED_SEARCHES) as SavedSearch[]) all.set(`search ${search.id}`, asRead(await bodyOfSearch(search, this.keys)));
    return all;
  }

  /** The files that something names here, those of them that a note does, and those that are stored */
  async files(): Promise<{ named: Set<string>; inNotes: Set<string>; stored: Set<string> }> {
    const db = getDB();
    const states = await db.getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[];
    const keysOf = (all: { attachments?: Attachment[] }[]) => all.flatMap(({ attachments }) => (attachments ?? []).map(({ data }) => data));
    const inNotes = keysOf([...await this.allNotes(), ...states.map(({ conflictData }) => ({ attachments: conflictData?.serverAttachments as Attachment[] | undefined }))]);
    return { named: new Set([...inNotes, ...keysOf(await db.getAll(STORES.NOTE_VERSIONS))]), inNotes: new Set(inNotes), stored: new Set((await db.getAllKeys(STORES.ATTACHMENTS)).map(String)) };
  }

  /** Every record of the vault, as it is stored */
  async dump(): Promise<string> {
    const db = getDB();
    const all: unknown[] = [];
    for (const name of db.objectStoreNames) if (name !== STORES.ATTACHMENTS) all.push(name, await db.getAllKeys(name), await db.getAll(name));
    return JSON.stringify(all);
  }
}
