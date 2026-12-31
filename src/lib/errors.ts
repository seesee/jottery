/**
 * Typed error classes for consistent error handling across the application.
 *
 * Error categories:
 * - ApplicationLockedError: User needs to unlock the app
 * - NotFoundError: Resource (note, attachment, etc.) not found
 * - DatabaseError: IndexedDB or storage issues
 * - AuthenticationError: Password/credentials issues
 * - CryptoError: Encryption/decryption failures
 * - ValidationError: Input validation failures
 * - SyncError: Synchronisation failures
 * - InitialisationError: App setup/init issues
 */

/**
 * Base class for all application errors.
 * Provides consistent error structure and optional cause chaining.
 */
export class AppError extends Error {
  /** Original error that caused this error */
  readonly cause?: Error;

  constructor(message: string, cause?: Error) {
    super(message);
    this.name = 'AppError';
    this.cause = cause;

    // Maintain proper stack trace in V8 environments
    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, this.constructor);
    }
  }
}

/**
 * Thrown when an operation requires the app to be unlocked.
 * UI should prompt user to unlock.
 */
export class ApplicationLockedError extends AppError {
  constructor(message = 'Application is locked') {
    super(message);
    this.name = 'ApplicationLockedError';
  }
}

/**
 * Thrown when a requested resource cannot be found.
 */
export class NotFoundError extends AppError {
  /** Type of resource that wasn't found */
  readonly resourceType: string;
  /** ID of the resource that wasn't found */
  readonly resourceId?: string;

  constructor(resourceType: string, resourceId?: string) {
    const message = resourceId
      ? `${resourceType} '${resourceId}' not found`
      : `${resourceType} not found`;
    super(message);
    this.name = 'NotFoundError';
    this.resourceType = resourceType;
    this.resourceId = resourceId;
  }
}

/**
 * Thrown when database operations fail.
 */
export class DatabaseError extends AppError {
  /** The operation that failed */
  readonly operation: string;

  constructor(operation: string, message: string, cause?: Error) {
    super(`Database ${operation} failed: ${message}`, cause);
    this.name = 'DatabaseError';
    this.operation = operation;
  }
}

/**
 * Thrown when authentication fails (wrong password, etc.).
 */
export class AuthenticationError extends AppError {
  constructor(message = 'Authentication failed') {
    super(message);
    this.name = 'AuthenticationError';
  }
}

/**
 * Thrown when encryption or decryption fails.
 */
export class CryptoError extends AppError {
  /** The crypto operation that failed */
  readonly operation: 'encrypt' | 'decrypt' | 'derive' | 'hash';

  constructor(operation: 'encrypt' | 'decrypt' | 'derive' | 'hash', message: string, cause?: Error) {
    super(`${operation} failed: ${message}`, cause);
    this.name = 'CryptoError';
    this.operation = operation;
  }
}

/** The text of a stored note can't be decrypted: it is damaged, or was encrypted with another key. */
export class NoteUnreadableError extends CryptoError {
  constructor(noteId: string, cause?: Error) {
    super('decrypt', `note ${noteId}`, cause);
    this.name = 'NoteUnreadableError';
  }
}

/**
 * Thrown when input validation fails.
 */
export class ValidationError extends AppError {
  /** Field that failed validation */
  readonly field?: string;

  constructor(message: string, field?: string) {
    super(message);
    this.name = 'ValidationError';
    this.field = field;
  }
}

/**
 * Thrown when synchronisation fails.
 */
export class SyncError extends AppError {
  /** HTTP status code if applicable */
  readonly statusCode?: number;
  /** Whether the error is recoverable */
  readonly recoverable: boolean;

  constructor(message: string, options?: { statusCode?: number; recoverable?: boolean; cause?: Error }) {
    super(message, options?.cause);
    this.name = 'SyncError';
    this.statusCode = options?.statusCode;
    this.recoverable = options?.recoverable ?? true;
  }
}

/**
 * Thrown when app initialisation fails.
 */
export class InitialisationError extends AppError {
  constructor(message: string, cause?: Error) {
    super(message, cause);
    this.name = 'InitialisationError';
  }
}

/**
 * Type guard for ApplicationLockedError.
 */
export function isApplicationLockedError(error: unknown): error is ApplicationLockedError {
  return error instanceof ApplicationLockedError;
}

/**
 * Safely extract error message from unknown error type.
 */
export function getErrorMessage(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  if (typeof error === 'string') {
    return error;
  }
  return 'An unknown error occurred';
}

/**
 * The notes password could not open the account key the server holds. Either the
 * password is wrong, or an older client wrapped the key with the account password.
 * The account password is deliberately not tried: the server sees it, so it could
 * use it to wrap a key of its own choosing.
 */
export class AccountKeyUnreadableError extends AppError {
  constructor(cause?: Error) {
    super('Could not unwrap the account key with the notes password', cause);
    this.name = 'AccountKeyUnreadableError';
  }
}

/**
 * The note is locked or archived, so what it holds can't be changed until it is
 * unlocked or unarchived.
 */
export class NoteReadOnlyError extends AppError {
  constructor(noteId: string) {
    super(`Note ${noteId} is locked or archived`);
    this.name = 'NoteReadOnlyError';
  }
}

/**
 * The note was edited, locked, archived or synced to other contents after an operation
 * read it, so what that worked out no longer fits. Nothing was written; it can be tried
 * again.
 */
export class NoteChangedError extends AppError {
  constructor(noteId: string) {
    super(`Note ${noteId} changed while it was being updated`);
    this.name = 'NoteChangedError';
  }
}

/**
 * The other side of a conflict isn't the one that was shown to the user any more, or the
 * conflict is over. Nothing was written: show it again as it is now.
 */
export class ConflictChangedError extends AppError {
  constructor(noteId: string) {
    super(`The conflict of note ${noteId} changed since it was shown`);
    this.name = 'ConflictChangedError';
  }
}

/** The note doesn't list the attachment it was asked to change. */
export class AttachmentNotOnNoteError extends AppError {
  constructor(noteId: string, attachmentId: string) {
    super(`Note ${noteId} has no attachment ${attachmentId}`);
    this.name = 'AttachmentNotOnNoteError';
  }
}

/**
 * A version can't be restored, as some of its attachments aren't on this device, couldn't
 * be fetched and aren't on the note now. The note is as it was.
 */
export class VersionAttachmentsMissingError extends AppError {
  /** How many attachments the reason applies to */
  readonly count: number;
  /** Whether the server lacks them too, or they may yet be fetched another time */
  readonly reason: 'not-on-server' | 'unreachable';

  constructor(count: number, reason: 'not-on-server' | 'unreachable') {
    super(`${count} attachment(s) of the version could not be fetched: ${reason}`);
    this.name = 'VersionAttachmentsMissingError';
    this.count = count;
    this.reason = reason;
  }
}

/**
 * The account already has a key, so this device isn't the first one. Uploading
 * this device's key would replace the account's real key.
 */
export class AccountKeyExistsError extends AppError {
  constructor() {
    super('This account already has an encryption key');
    this.name = 'AccountKeyExistsError';
  }
}

/**
 * Adopting the account's key would leave this device's notes unreadable, and the
 * first sync would then push them to the account as junk.
 */
export class LocalNotesOrphanedError extends AppError {
  constructor() {
    super('Notes on this device are encrypted with a different key');
    this.name = 'LocalNotesOrphanedError';
  }
}

/**
 * The browser ran out of storage while restoring a backup. The backup file itself
 * is fine, so it can be restored again once there is room.
 */
export class BackupStorageFullError extends AppError {
  constructor(cause?: Error) {
    super('The browser ran out of storage while restoring', cause);
    this.name = 'BackupStorageFullError';
  }
}
