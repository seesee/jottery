/**
 * Application constants
 *
 * Centralised location for magic numbers and configuration values.
 * Grouped by domain for easy discovery and maintenance.
 */

// =============================================================================
// UI Constants - Virtual Scrolling
// =============================================================================

/** Initial estimated height per note item in pixels (before measurement) */
export const VIRTUAL_SCROLL_ESTIMATED_ITEM_HEIGHT = 80;

/** Number of items to render outside viewport for smooth scrolling */
export const VIRTUAL_SCROLL_OVERSCAN = 15;

/** Minimum items to render to prevent empty/broken scroll states */
export const VIRTUAL_SCROLL_MIN_VISIBLE_ITEMS = 30;

/** Batch size for processing notes in conflict checks */
export const CONFLICT_CHECK_BATCH_SIZE = 50;

// =============================================================================
// UI Constants - Editor
// =============================================================================

/** Delay in milliseconds before auto-saving after user stops typing */
export const EDITOR_AUTOSAVE_DELAY_MS = 1000;

/** Delay to clear drag state after drop completes (outliner) */
export const OUTLINER_DRAG_CLEAR_DELAY_MS = 100;

// =============================================================================
// UI Constants - Animations & Transitions
// =============================================================================


/** Interval for landing page carousel auto-advance in milliseconds */
export const CAROUSEL_INTERVAL_MS = 10000;


// =============================================================================
// Search Constants
// =============================================================================

/** Maximum filtered results before hiding cross-mode match hint */
export const SEARCH_MAX_RESULTS_FOR_CROSS_MODE_HINT = 10;

// =============================================================================
// Sync Constants
// =============================================================================

/** Number of notes to push per batch to avoid memory limits */
export const SYNC_PUSH_BATCH_SIZE = 100;

/**
 * Target size of one push, counting note content and attachment data as the server
 * does. The default account limit is 5 MB, and a push over it fails entirely.
 */
export const SYNC_PUSH_MAX_BYTES = 4 * 1024 * 1024;

/** Number of notes to pull per batch (pagination) */
export const SYNC_PULL_BATCH_SIZE = 100;

/** Default auto-sync interval in minutes */
export const SYNC_AUTO_INTERVAL_MINUTES = 5;


// =============================================================================
// Crypto Constants
// =============================================================================

/**
 * PBKDF2 iteration count for key derivation.
 * Higher values = more secure but slower unlock.
 * OWASP recommends 600,000+ iterations for PBKDF2-SHA256 (2023).
 * Existing databases retain their stored iteration count for compatibility.
 */
export const CRYPTO_PBKDF2_ITERATIONS = 600000;

/**
 * PBKDF2 iteration count for the wrapping key (envelope encryption).
 * Higher than daily unlock since wrapping only happens during onboarding/migration.
 */
export const CRYPTO_WRAPPING_ITERATIONS = 1_000_000;

/**
 * KDF version for wrapped key derivation.
 * 1 = PBKDF2-HMAC-SHA256, 2 = Argon2id (future)
 */
export const CRYPTO_WRAPPING_KDF_VERSION = 1;

/** The most iterations a blob may ask for: enough to cover a real increase, not to hang the app */
export const CRYPTO_WRAPPING_MAX_ITERATIONS = 20_000_000;

// =============================================================================
// Security Constants
// =============================================================================

/** Default auto-lock timeout in minutes */
export const DEFAULT_AUTO_LOCK_TIMEOUT_MINUTES = 15;

// =============================================================================
// Limits & Thresholds
// =============================================================================

/** Maximum lines to process in calculator extension */
export const CALC_MAX_LINES = 500;

/** Maximum errors to display in calculator extension */
export const CALC_MAX_TOTAL_ERRORS = 50;

/** Longest the calculator extension spends on one pass over a note */
export const CALC_MAX_EVALUATION_MS = 1000;

/** Maximum length for notebook ID in path */
export const MAX_NOTEBOOK_ID_LENGTH = 50;


// =============================================================================
// App Update Constants
// =============================================================================

/** Interval for checking app updates in milliseconds (5 minutes) */
export const APP_UPDATE_CHECK_INTERVAL_MS = 5 * 60 * 1000;

// =============================================================================
// Backup Scheduler Constants
// =============================================================================

/** Interval for checking backup reminders in milliseconds (1 hour) */
export const BACKUP_REMINDER_CHECK_INTERVAL_MS = 60 * 60 * 1000;

/** Interval for checking auto-backup triggers in milliseconds (15 minutes) */
export const BACKUP_AUTO_CHECK_INTERVAL_MS = 15 * 60 * 1000;

/** Milliseconds in a day */
export const MS_PER_DAY = 24 * 60 * 60 * 1000;

/** Milliseconds in a week */
export const MS_PER_WEEK = 7 * MS_PER_DAY;

/** Milliseconds in a month (30 days) */
export const MS_PER_MONTH = 30 * MS_PER_DAY;

/**
 * A pull that deletes more live notes than this is held for the user to look at: the larger of
 * a number, and a share of all the notes that aren't in the bin. Nothing authenticates the
 * deletions of version 1, so without this a compromised server could wipe every device.
 * Emptying a bin elsewhere doesn't count: those notes are in the bin here too.
 */
export const MASS_DELETION_MINIMUM = 10;
export const MASS_DELETION_SHARE = 0.25;
