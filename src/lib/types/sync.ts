/**
 * Sync-related types and interfaces
 */

// Sync metadata stored in IndexedDB
export interface SyncMetadata {
  lastSyncAt?: string;           // ISO 8601 - last successful sync
  lastPushAt?: string;            // ISO 8601 - last push attempt
  lastPullAt?: string;            // ISO 8601 - last pull attempt
  apiKey?: string;                // Encrypted API key (JSON stringified EncryptionResult)
  clientId?: string;              // UUID assigned by server
  userId?: string;                // User ID (for multi-user systems)
  userEmail?: string;             // User email (for multi-user systems)
  syncEnabled: boolean;
  syncEndpoint: string;
  autoSyncInterval?: number;      // Minutes (0 = disabled, default: 5)
  /**
   * This device has opened or uploaded the account's wrapped key. That proves the
   * blob isn't old-format, so if it later won't open, the password changed on
   * another device and it must not be replaced.
   */
  serverKeyVerified?: boolean;
  /** A password change here hasn't reached the server yet. Retried at unlock. */
  serverKeyStale?: boolean;
  /** A hash of the account's wrapped key as this device last opened or uploaded it. Absent for one that did so before this was noted */
  serverKeySeen?: string;
  /** Opaque position in the server's change sequence. Sent back, never interpreted. */
  pullCursor?: string;
  /** The one full pull on moving to the cursor has been done (see docs/sync-protocol.md) */
  cursorFullPullDone?: boolean;
  /** Inbox items accepted here that the server hasn't confirmed deleting yet */
  acceptedInboxIds?: string[];
  pendingDeviceName?: string;     // Device name for pending clone-device call (during import)
  /** Of the account's own state, what was seen and answered here. Absent until there is something (services/syncAccount.ts) */
  account?: AccountNotes;
}

/** Nothing of this decides what is sent: it is for what the person is shown, and not asked again */
export interface AccountNotes {
  /** The upgrade was offered once, so from now on it is in the settings */
  isOffered?: true;
  /** The server's notes were deleted. Nothing syncs until the person has them uploaded. `paused`: they chose not to yet */
  emptied?: 'asked' | 'paused';
  /** The person stopped this device's move, so it isn't to go on by itself */
  isMoveStopped?: true;
  /** Why this vault's password isn't the account's, while it is marked so. Without one, no more is known */
  passwordCase?: PasswordCase;
}

/** `cannotOpen` says less: nobody knows why. `damaged`: no password would open it */
export type PasswordCase = 'changedElsewhere' | 'cannotOpen' | 'damaged';

// Per-note sync tracking
export interface NoteSyncMetadata {
  noteId: string;
  syncedAt: string;               // ISO 8601
  syncHash: string;               // SHA-256 of encrypted content
  serverVersion: number;          // Version on server
  lastSyncStatus: 'synced' | 'pending' | 'conflict' | 'error';
  errorMessage?: string;
  conflictData?: ConflictData;    // Server version data when in conflict
  /**
   * The token that once stood for both sides of a conflict, which is why this side got another.
   * It proves nothing of the other side then (docs/sync-rules-fixture.json, casesOfReplacedSide).
   * It isn't in `conflictData`, as joining ends a conflict and may raise it again, and it
   * stays after the person's choice and after a disconnect.
   */
  tokenOfTwo?: string;
  /**
   * A conflict that was open as this device was disconnected, and whose other side's token stands
   * for this side too, or is in its chain. Without it, joining would take the note for one that is
   * built on the other side. Joining opens it again. Whatever sets the status before that, such as
   * a sync by version 1, has dealt with the note, and this goes.
   */
  leftConflict?: ConflictData;
  /** Attachments of this note the server already has, so their blobs needn't be sent again */
  uploadedAttachmentIds?: string[];
  /**
   * Attachments whose blobs the server still has to be sent, although it has accepted
   * the note. These win over `uploadedAttachmentIds`, where a pull lists every
   * attachment of the note.
   */
  pendingAttachmentIds?: string[];
}

/**
 * A note or search that was deleted for good. Until this device joins a sealed account it
 * has only the first three, and is always a note's.
 */
export interface DeletionRecord {
  id: string;
  deletedAt: string;
  /** The server has the deletion */
  synced: boolean;
  /** What was deleted. A note, if it doesn't say */
  kind?: 'note' | 'search';
  /** The revision that the deletion itself is, and its chain, newest first */
  token?: string;
  chain?: string[];
  /** The last token of the item that a server accepted. Once this is synced, the deletion's own is */
  acceptedToken?: string;
}

/** A device that has joined a sealed account. It has joined for as long as this is stored */
export interface SealedDevice {
  /** The account's sync key under this vault's master key, as JSON */
  wrappedSyncKey: string;
  generation: number;
  keyId: string;
  /** Opaque position in the server's sealed items. Not `pullCursor`, which is for version 1 */
  cursor?: string;
  /** When a pull from the beginning last reached the end */
  lastFullPull?: string;
  /** A later one has begun, and the cursor is its own */
  isPullingAll?: true;
  /** Items that couldn't be verified since such a pull last began, beyond those that are recorded. One pulled twice counts twice */
  unverifiedMore?: number;
  /** The step of joining that comes next (sealedJoinRules.ts). Without one, that is done */
  joinStage?: 'prepare' | 'pull' | 'compare';
  /** The server's time of the wrapped key when it was last read or written. Opaque: compared, and sent back */
  keyUpdatedAt?: string;
  /** What the server is to be sent first of all, once it can be */
  owedKey?: OwedKey;
  /**
   * Hashes of the last wrapped keys that this device made for the server since it joined, the
   * newest last. A key there with one of them is this device's own, whatever became of the reply.
   */
  ownKeys?: string[];
  /** The server's key doesn't open with this vault's password, as far as is known: what was owed was dropped, or couldn't be made */
  passwordChangedElsewhere?: true;
}

/**
 * This very key, wrapped with a password that the server doesn't know of yet. It is stored in
 * place of the password, which is kept nowhere.
 */
export interface OwedKey {
  wrappedKey: string;
  /** The server's time of the key that it is to replace, and of no later one. Unknown, it replaces any */
  keyUpdatedAt?: string;
}

/** What is remembered of an account by its user id, for as long as the vault exists: joining, leaving or changing it takes nothing away */
export interface SeenAccount {
  /** The highest that this device has joined, or written itself. What a server merely says counts as 1 at most (see `readSituation`) */
  generation: number;
  /** This device has joined it once */
  hasJoined?: true;
}

/**
 * A key that this device made for the account, from before it is sent until this device has
 * joined with it: the first one, or that of a copy which a move prepares. If the vault names it,
 * it was stored, whatever became of the reply.
 */
export interface MoveRecord {
  /** Under this vault's master key, as JSON, like `wrappedSyncKey` */
  wrappedPendingKey: string;
  generation: number;
  keyId: string;
  purpose: 'firstKey' | 'upgrade' | 'replaceKey';
  /** Hashes of this key as it was wrapped for the server, like a joined device's. Each is stored before that is sent */
  ownKeys?: string[];
  /**
   * This very key under the vault's password of now, if that was changed since it was made.
   * Whatever gives the server the key gives it this
   */
  owedWrappedKey?: string;
  /** The server's name for the move. A first key needs none */
  moveId?: string;
  /** Opaque position in the copy that is moved */
  cursor?: string;
  /** The time of the wrapped key from before the move, which its commit is to replace */
  keyUpdatedAt?: string;
  /** Stored before a commit is sent, and taken away once the server has said that it wasn't made, or if it never went. Until then nobody is to be told that nothing came of it */
  isCommitSent?: true;
}

/**
 * What became of an item or a file in a move. Its place is `moveItemKey`, and it says nothing of
 * what is in it, but encrypted
 */
export interface MoveItem {
  /** `named`: read, and nothing more is known. `absent`: the server has no such file, or no such item any more */
  state: 'named' | 'taken' | 'absent' | 'cannotConvert';
  /** For `cannotConvert` */
  reason?: MoveTrouble;
  /** Which part of it is to blame */
  field?: string;
  /** The note that a version or a file belongs to. Several can name a file, and this is the first that did */
  noteId?: string;
  /** What the new copy has, if it took it */
  rev?: string;
  /** As the server counts it, or as it would have */
  size?: number;
  /** A deletion */
  gone?: true;
  /** It can't be converted as it is now, but the new copy has an earlier state of it, or an earlier content */
  hasEarlier?: true;
  /** For `cannotConvert`: a hash of it as the server sent it. The person agrees to leave that behind, and not whatever takes its place */
  entry?: string;
  /** A note that could be kept under other ids, its own or its files' */
  canCopy?: true;
  /** The note that this device has made of it, or of the note that a version belongs to */
  copiedTo?: string;
  /** For a note: the `entry` that the copy has */
  copiedFrom?: string;
  /** What the copy was stored as (`markOf` in sealedMove.ts), which it no longer is once somebody has touched it */
  copiedAs?: string;
  /** Files that copies of this note name and that the server didn't have: under which id it has them, and which note is to get them as what */
  copyLacks?: { from: string; to: string; noteId: string }[];
  /** Its title and date under this vault's key, for what can't be converted. Of a file, its name */
  about?: string;
}

/** `badId`: one that isn't allowed in a sealed account. `refused`: the server doesn't take it, and doesn't say why */
export type MoveTrouble = 'unreadable' | 'badId' | 'badDate' | 'tooLarge' | 'refused';

export type SealedKind = 'note' | 'version' | 'search';

/** An item of version 2 of the sync protocol, as it is sent and received (docs/sync-protocol.md) */
export interface SealedItem {
  /** A SealedKind, or one that a later client has added */
  kind: string;
  id: string;
  noteId: string | null;
  rev: string;
  ancestors: string[];
  blobs: string[];
  gone: boolean;
  /** The sealed body, as bytes. Base64 is for the request only */
  data: Uint8Array;
}

/** An item from the server that couldn't be verified, and so wasn't stored */
export interface UnverifiedItem {
  kind: SealedKind | 'file';
  id: string;
  /** The server's name for the revision, if it gave one. A file has none */
  rev?: string;
  /** For a version: the note that the server says it is of */
  noteId?: string;
  reason: string;
  /** The person chose this device's copy, so the next push says that it knows that revision */
  isReplaced?: true;
}

/** What the server refused by itself, to be tried again once it changes or a day later */
export interface HeldBackItem {
  kind: SealedKind | 'file';
  id: string;
  /** The item's token when it was refused. A file has none, as it never changes */
  token?: string;
  reason: string;
  at: string;
}

/** What the server can say it holds. Notes and searches have `serverHash`, and deletions `synced` */
export type SentKind = 'version' | 'file';

/** How often in a row the connection was lost while a file was sent. The server may have closed it on one that is too large */
export interface LostUploads {
  lost: number;
}

/** The state of a note that the server had taken, and has lost since. It goes up again, and counts as unchanged meanwhile */
export interface LostState {
  token: string;
}

/** `brought`: the pull of this joining had something under that name, so it isn't to be sent for being missing there */
export type SealedSyncRecord = SealedDevice | UnverifiedItem | HeldBackItem | LostUploads | LostState | { sent: true } | { brought: true };

// Current sync status for UI display
export interface SyncStatus {
  isEnabled: boolean;
  isSyncing: boolean;
  lastSyncAt?: string;
  lastError?: string;
  pendingNotes: number;
  conflictCount: number;
  clientId?: string;
  syncEndpoint?: string;
}

// Sync saved search structure (matches server expectations)
export interface SyncSavedSearch {
  id: string;
  name: string;
  query: string;
  order: number;
  createdAt: string;
  modifiedAt: string;
  deleted: boolean;
  deletedAt?: string;
  version: number;
}

// Push request payload
export interface SyncPushRequest {
  notes: SyncNote[];
  attachments: SyncAttachment[];
  versions: SyncNoteVersion[];
  savedSearches?: SyncSavedSearch[];
  /** Hard-deleted note IDs (from emptying trash) */
  deletions?: SyncDeletion[];
  /** Each note's attachments are its complete list, so the server can remove what's gone */
  attachmentsAuthoritative?: boolean;
}

// Note structure for sync (matches server expectations)
export interface SyncNote {
  id: string;
  createdAt: string;
  modifiedAt: string;
  content: string;              // Encrypted JSON string
  tags: string[];               // Array of encrypted JSON strings
  attachments: AttachmentRef[];
  pinned: boolean;
  archived: boolean;
  archivedAt?: string;
  locked?: boolean;
  lockedAt?: string;
  deleted: boolean;
  deletedAt?: string;
  version: number;
  wordWrap?: boolean;
  syntaxLanguage?: string;
  showPreview?: boolean;
  color?: string;               // Semantic color name (unencrypted)
  // Hash chain fields for git-like conflict detection
  contentHash?: string;         // SHA-256 of content + tags + attachments + change fields
  parentHash?: string | null;   // Hash of previous version (null for new notes)
  hashChain?: string[];         // Array of ancestor hashes (max 50)
}

// Attachment reference (metadata only)
export interface AttachmentRef {
  id: string;
  filename: string;             // Encrypted
  mimeType: string;
  size: number;
  data: string;                 // Reference ID
  extra?: string;               // Only in a stored conflict: as for a note's attachment
}

// Attachment with binary data (for sync transfer)
export interface SyncAttachment {
  id: string;
  data: string;                 // Base64 encoded encrypted blob
}

// Push response from server
export interface SyncPushResponse {
  accepted: SyncAccepted[];
  rejected: SyncRejected[];
  errors?: string[]; // Optional, for backward compatibility
  /** Deletions refused because the note has a newer edit. Older servers don't send it */
  rejectedDeletions?: string[];
  /** Notes skipped because they were permanently deleted after this edit. Older servers don't send it */
  skippedDeleted?: string[];
  attachmentWarnings?: AttachmentWarning[]; // Accepted notes referencing attachment data the server lacks
}

// One accepted note whose attachment references have no data on the server
export interface AttachmentWarning {
  noteId: string;
  attachmentIds: string[];
}

// Accepted note info
export interface SyncAccepted {
  id: string;
  serverVersion?: number; // Optional for backward compatibility
  syncedAt?: string; // Optional for backward compatibility
}

// Rejected note info (conflict) - includes full server note data for resolution
export interface SyncRejected {
  id: string;
  reason: string;
  serverModifiedAt: string;
  // Server note data for conflict resolution
  serverContent: string;           // Encrypted content
  serverTags: string[];            // Encrypted tags
  serverVersion: number;
  serverAttachments: AttachmentRef[];
  serverPinned: boolean;
  serverSyntaxLanguage?: string;
  serverWordWrap?: boolean;
  serverShowPreview?: boolean;
  // Hash chain fields for git-like conflict detection
  serverContentHash?: string;
  serverParentHash?: string | null;
  serverHashChain?: string[];
  // Ancestor data for 3-way merge (if divergence point found)
  ancestorHash?: string;
  ancestorContent?: string;        // Encrypted content of common ancestor
  ancestorTags?: string[];         // Encrypted tags of common ancestor
}

// Stored conflict data for resolution UI
export interface ConflictData {
  noteId: string;
  serverContent: string;           // Encrypted content
  serverTags: string[];            // Encrypted tags
  serverModifiedAt: string;
  serverVersion: number;
  serverAttachments: AttachmentRef[];
  serverPinned: boolean;
  serverSyntaxLanguage?: string;
  serverWordWrap?: boolean;
  serverShowPreview?: boolean;
  detectedAt: string;              // When conflict was detected (ISO 8601)
  // What only a sealed conflict has. Version 1's sync leaves these out
  serverCreatedAt?: string;
  serverArchived?: boolean;
  serverArchivedAt?: string;
  serverLocked?: boolean;
  serverLockedAt?: string;
  serverDeleted?: boolean;         // In the bin there
  serverBinnedAt?: string;         // Since when: the copy's own deletedAt, which serverDeletedAt isn't
  serverColor?: string;
  serverExtra?: string;            // Encrypted JSON: fields of the copy that this client doesn't know
  // Set if the note was then permanently deleted elsewhere: that time, or an earlier one. In a
  // sealed conflict the server's hash and chain are then the deletion's, and the rest is the last copy
  serverDeletedAt?: string;
  // Hash chain fields for git-like conflict detection
  serverContentHash?: string;
  serverParentHash?: string | null;
  serverHashChain?: string[];
  // Set if the other side isn't known to be what the server has: it is a copy that this device
  // had stored, such as another tab's, or from a sealed account that it has left. This is the
  // last hash of the note that a server took, or null
  serverAcceptedHash?: string | null;
  // Ancestor data for 3-way merge (if divergence point found)
  ancestorHash?: string;           // Hash of common ancestor
  ancestorContent?: string;        // Encrypted content of common ancestor
  ancestorTags?: string[];         // Encrypted tags of common ancestor
}

// Pull request payload
export interface SyncPullRequest {
  /** Selects cursor mode. A server that doesn't know it ignores it */
  cursor?: string;
  lastSyncAt?: string;
  knownNoteIds: string[];
  knownAttachmentIds: string[];
  // Pagination support for large datasets
  limit?: number;
  offset?: number;
}

// Inbox item (unencrypted, pending acceptance)
export interface InboxItem {
  id: string;
  content: string;
  tags: string[];
  createdAt: string;
  source?: string;
  sizeBytes: number;
}

// Pull response from server
export interface SyncPullResponse {
  notes: SyncNote[];
  deletions?: SyncDeletion[]; // Optional for backward compatibility
  attachments: SyncAttachment[];
  versions: SyncNoteVersion[];
  savedSearches?: SyncSavedSearch[];
  syncedAt?: string; // Optional for backward compatibility
  // Pagination metadata for large datasets
  totalCount?: number;
  hasMore?: boolean;
  /** Only from a server that supports the cursor */
  nextCursor?: string;
  // Inbox items (unencrypted, pending acceptance)
  inboxItems?: InboxItem[];
  inboxCount?: number;
}

// Deleted note info
export interface SyncDeletion {
  id: string;
  deletedAt: string;
}

// Note version for sync
export interface SyncNoteVersion {
  versionKey: string;        // `${noteId}:${version}`. One with another key isn't sent
  noteId: string;
  version: number;
  createdAt: string;
  syncedAt: string;
  content: string;           // Encrypted JSON string
  tags: string[];            // Array of encrypted JSON strings
  attachments: AttachmentRef[];
  syntaxLanguage?: string;
  wordWrap?: boolean;
  showPreview?: boolean;
  color?: string;            // Semantic color name (unencrypted)
  reason: 'sync' | 'manual-sync';
  // Hash chain fields for git-like conflict detection
  contentHash?: string;
  parentHash?: string | null;
}

// Server status response
export interface SyncStatusResponse {
  clientId: string;
  deviceName: string;
  serverLastModified: string;
  noteCount: number;
  lastSyncedAt?: string;
}

// Authentication/registration types
export interface AuthRegisterRequest {
  deviceName: string;
  deviceType: 'web' | 'cli';
}

export interface AuthRegisterResponse {
  apiKey: string;
  clientId: string;
  createdAt?: string; // Optional for backward compatibility
}
