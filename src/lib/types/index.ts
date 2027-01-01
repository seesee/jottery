/**
 * Barrel export for all type definitions
 */

// Models
export type {
  Note,
  Attachment,
  UserSettings,
  EncryptionMetadata,
  DecryptedNote,
  NoteVersion,
  DecryptedNoteVersion,
  SearchQuery,
  SearchTerm,
  SortOrder,
  Theme,
  LockState,
  ExportData,
  ExportNote,
  ExportAttachment,
  SyncOperation,
  KeyboardShortcut,
  KeyboardShortcuts,
  QuickCommandConfig,
  SavedSearch,
  ColorPalette,
} from './models';

export { DEFAULT_NOTE, DEFAULT_SETTINGS, DEFAULT_KEYBOARD_SHORTCUTS, DEFAULT_QUICK_COMMANDS, DEFAULT_COLOR_PALETTE } from './models';

// Repository interfaces
export type {
  Repository,
  NoteRepository,
  AttachmentRepository,
  SettingsRepository,
  EncryptionRepository,
  SyncRepository,
} from './repository';

// Crypto types
export type {
  MasterKey,
  KeyDerivationParams,
  EncryptionResult,
  DecryptionParams,
  CryptoService,
  KeyManager,
  ConflictResolver,
} from './crypto';

// Sync types
export type {
  SyncMetadata,
  NoteSyncMetadata,
  DeletionRecord,
  SealedDevice,
  OwedKey,
  SeenAccount,
  MoveRecord,
  MoveItem,
  MoveTrouble,
  SealedItem,
  SealedKind,
  SealedSyncRecord,
  SentKind,
  UnverifiedItem,
  HeldBackItem,
  LostState,
  LostUploads,
  SyncStatus,
  SyncPushRequest,
  SyncPushResponse,
  SyncPullRequest,
  SyncPullResponse,
  SyncNote,
  SyncNoteVersion,
  SyncAttachment,
  SyncSavedSearch,
  AttachmentRef,
  SyncAccepted,
  SyncRejected,
  SyncDeletion,
  AttachmentWarning,
  SyncStatusResponse,
  AuthRegisterRequest,
  AuthRegisterResponse,
  ConflictData,
  InboxItem,
  AccountNotes,
  PasswordCase,
} from './sync';

// Editor types (component refs and third-party library interfaces)
export type {
  CodeEditorRef,
  WysiwygEditorRef,
  HighlightJsInstance,
  PdfJsLib,
  PdfDocument,
  PdfPage,
  PdfViewport,
  CalcEvaluationResult,
  CalcValue,
  LandingFeature,
} from './editor';
