//! Version 2 of the API: sealed sync. Every route takes a device's API key.

use axum::{extract::rejection::JsonRejection, http::StatusCode, Json};

use crate::{
    config::Config,
    error::{AppError, AppResult},
};

pub mod blobs;
mod checks;
pub mod moves;
pub mod sync;
pub mod vault;

// The two kinds that the server treats differently from any other
const NOTE: &str = "note";
const VERSION: &str = "version";

/// The longest `kind`, which is made of `a` to `z`.
pub const MAX_KIND_LENGTH: usize = 20;

/// The longest id of an item, note or file, in bytes. An old version's id is its
/// note's UUID and a number.
pub const MAX_ID_LENGTH: usize = 200;

/// A revision: 16 bytes as base64url without padding.
pub const REV_LENGTH: usize = 22;

/// What sealing nothing takes: the format's byte, the nonce and the tag.
pub const MIN_SEALED_BYTES: usize = 29;

/// The most one item's ancestors may take, and the most its file ids may, in
/// bytes. There is no limit on their number: a device keeps every revision since
/// its last sync, so a long time offline makes a long list, and refusing that
/// would keep the note from ever syncing again.
pub const MAX_LIST_BYTES: usize = 1024 * 1024;

/// The most items in one request. Each takes several statements, all under the one
/// write lock, however small it is.
pub const MAX_PUSH_ITEMS: usize = 1000;

/// The most ids in one reply's `missingBlobs`. A client that has uploaded those
/// pushes the same items again, and is told of the next.
pub const MAX_MISSING_BLOBS: usize = 1000;

/// How much one page of a pull may carry, by `counted_size`; the first item always
/// goes. Also how much the server's copies in one push's reply may take.
pub const PAGE_BYTES: i64 = 16 * 1024 * 1024;

/// How long a move may go without activity before another device can take it over.
pub const MOVE_IDLE_MINUTES: i64 = 15;

/// How long a move may go without activity before housekeeping ends it.
pub const MOVE_RETENTION_DAYS: i64 = 7;

/// How long the copy from before the upgrade is kept, for the operator to recover from.
pub const OLD_COPY_RETENTION_DAYS: i64 = 30;

/// The most items and files in one page of what has arrived of a move's copy.
pub const MOVE_PAGE_ENTRIES: usize = 2000;

/// The most entries in one refusal's `absent`. A client that has sent or named those is
/// told of the next.
pub const MAX_ABSENT: usize = 1000;

/// The most a commit's body may take: two lists of `MAX_LIST_BYTES`, with room for what
/// JSON adds to each id.
pub const COMMIT_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// The most sealed data one item may hold: a note's content, and room for all that
/// is sealed with it.
pub fn max_item_bytes(config: &Config) -> usize {
    config.max_note_content_size + 1024 * 1024
}

/// The most a request with items may take, as JSON. `MAX_PAYLOAD_SIZE` is only the least
/// it can be: the largest item, and a page's worth of a move's copy, have to get through
/// whatever it says, or they could never sync.
pub fn items_body_limit(config: &Config) -> usize {
    // What names, lists and quotes can take beside the data
    const REST: usize = 8 * 1024 * 1024;
    let data = max_item_bytes(config).max(PAGE_BYTES as usize);
    config.max_payload_size.max(data.div_ceil(3) * 4 + REST)
}

/// The body of a request, which may hold sealed data. The framework's own error
/// for one it can't read quotes from it; this one doesn't.
fn read_body<T>(body: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    match body {
        Ok(Json(body)) => Ok(body),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Err(AppError::PayloadTooLarge("The request is too large".to_string()))
        }
        Err(_) => Err(AppError::BadRequest("The request can't be read".to_string())),
    }
}
