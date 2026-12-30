-- Sealed sync: every synced thing is an item the server stores and can't read.
--
-- These tables sit beside the old ones, which keep their rows until an account
-- has moved and the kept copy has expired. Items, their file links and files are
-- keyed by generation, so a copy being prepared is simply the next one and the
-- switch is one small update.
--
-- Only an account's removal takes its rows with it. Removing a device clears the
-- record of which one wrote them, as in migration 016, and never removes data.

-- An account with no row here has not moved; the server works out what it is.
CREATE TABLE vaults (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('empty', 'ready')),
    generation INTEGER NOT NULL,
    key_id TEXT,
    wrapped_key TEXT,                       -- Opaque: only a client can unwrap it
    key_updated_at TEXT,
    old_copy_expires_at TEXT,               -- When the kept old copy may be removed; NULL if none is
    -- A device can only join a ready vault by unwrapping its key
    CHECK (state != 'ready' OR (key_id IS NOT NULL AND wrapped_key IS NOT NULL))
);

-- One move at a time per account
CREATE TABLE vault_moves (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    move_id TEXT NOT NULL,
    client_id TEXT REFERENCES clients(id) ON DELETE SET NULL,
    generation INTEGER NOT NULL,            -- The one being prepared
    started_at TEXT NOT NULL,
    active_at TEXT NOT NULL,
    prepared_bytes INTEGER NOT NULL DEFAULT 0 -- What the new copy takes, for the quota
);

CREATE TABLE items (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    note_id TEXT,                           -- NULL for what belongs to no note
    rev TEXT NOT NULL,
    ancestors TEXT NOT NULL,                -- JSON array of earlier revs
    gone INTEGER NOT NULL DEFAULT 0,        -- 0 or 1
    data BLOB NOT NULL,                     -- Sealed; the server never reads it
    seq INTEGER NOT NULL,                   -- From sync_state, in commit order
    client_id TEXT REFERENCES clients(id) ON DELETE SET NULL,
    received_at TEXT NOT NULL,
    PRIMARY KEY (user_id, generation, kind, id)
);

CREATE INDEX idx_items_seq ON items(user_id, generation, seq);
CREATE INDEX idx_items_note ON items(user_id, generation, note_id);
-- For removing a device, which clears its id here. vault_moves needs none: it
-- holds at most one row per account.
CREATE INDEX idx_items_client ON items(client_id);

-- Which files each item names. The file itself may not have arrived yet.
CREATE TABLE item_blobs (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    blob_id TEXT NOT NULL,
    PRIMARY KEY (user_id, generation, kind, item_id, blob_id)
) WITHOUT ROWID;

CREATE INDEX idx_item_blobs_blob ON item_blobs(user_id, generation, blob_id);

-- Rows are never updated: SQLite rewrites a whole row, file included, whenever
-- any column of it changes. What changes about a file is kept in unused_blobs.
CREATE TABLE blobs (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    id TEXT NOT NULL,
    data BLOB NOT NULL,                     -- Sealed; the server never reads it
    received_at TEXT NOT NULL,
    PRIMARY KEY (user_id, generation, id)
);

-- Held files that no live item names, so that they can be removed in time
CREATE TABLE unused_blobs (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    blob_id TEXT NOT NULL,
    since TEXT NOT NULL,                    -- When it went unnamed, or arrived so
    PRIMARY KEY (user_id, generation, blob_id)
) WITHOUT ROWID;

-- Housekeeping looks for each account's old binned notes under the write lock, and
-- would otherwise read every note the account has
CREATE INDEX idx_notes_binned ON notes(user_id, server_modified_at) WHERE deleted = 1;
